use super::auth::run_git_network_command_to;
use super::checkout::{git_output, git_said};
use super::messages::error;
use super::process::OperationCancel;
use super::{GitProject, GitProjectEvent};
use crate::types::GitOperationKind;
use anyhow::{Context as _, Result};
use git2::Repository;
use gpui::{AsyncApp, Context, Task, WeakEntity};
use rgitui_i18n::{msg, Message};
use std::path::{Path, PathBuf};

/// Information about a submodule in the repository.
#[derive(Debug, Clone)]
pub struct SubmoduleInfo {
    /// Name of the submodule (from .gitmodules)
    pub name: String,
    /// Path relative to repository root
    pub path: PathBuf,
    /// URL of the submodule
    pub url: String,
    /// Branch configured for submodule (if any)
    pub branch: Option<String>,
    /// OID in HEAD tree (what the superproject expects)
    pub head_oid: Option<String>,
    /// OID in index (staged version)
    pub index_oid: Option<String>,
    /// OID in working directory (currently checked out)
    pub workdir_oid: Option<String>,
    /// Whether the submodule is initialized
    pub is_initialized: bool,
}

impl SubmoduleInfo {
    /// Returns a human-readable status string for this submodule.
    pub fn status(&self) -> &'static str {
        if !self.is_initialized {
            return "not initialized";
        }
        match (&self.head_oid, &self.workdir_oid) {
            (Some(head), Some(workdir)) if head == workdir => "up to date",
            (Some(_), Some(_)) => "modified",
            (Some(_), None) => "not checked out",
            (None, _) => "no commit",
        }
    }
}

/// Compute the status of all submodules in the repository.
pub fn compute_submodules(repo: &Repository) -> Result<Vec<SubmoduleInfo>> {
    let submodules = repo
        .submodules()
        .context("Failed to enumerate submodules")?;

    let mut result = Vec::new();
    for submodule in submodules {
        let name = submodule.name().unwrap_or("unknown").to_string();
        let path = submodule.path().to_path_buf();
        let url = submodule.url().ok().flatten().unwrap_or("").to_string();
        let branch = submodule.branch().ok().flatten().map(str::to_string);

        let head_oid = submodule.head_id().map(|oid| oid.to_string());
        let index_oid = submodule.index_id().map(|oid| oid.to_string());
        let workdir_oid = submodule.workdir_id().map(|oid| oid.to_string());

        // A submodule is initialized if its repository exists
        let is_initialized = submodule.open().is_ok();

        result.push(SubmoduleInfo {
            name,
            path,
            url,
            branch,
            head_oid,
            index_oid,
            workdir_oid,
            is_initialized,
        });
    }

    Ok(result)
}

/// Bring the submodule `name` at `path` in the checkout at `worktree_path` to
/// the commit the checkout records for it, cloning it first if need be, and its
/// own submodules with it.
///
/// git does all of it: libgit2 is built without the network transports. It
/// refuses to touch a submodule whose uncommitted changes are in the way.
/// `options` go before the subcommand.
fn update_submodule(worktree_path: &Path, name: &str, path: &Path, options: &[&str]) -> Result<()> {
    let path = path
        .to_str()
        .with_context(|| format!("The path of the submodule {name} is not valid UTF-8."))?;
    // This writes the URL the clone will use into the configuration, with a
    // relative one in `.gitmodules` resolved: the host to have credentials for.
    let init = git_output(
        worktree_path,
        &["--literal-pathspecs", "submodule", "init", "--", path],
    )?;
    if !init.status.success() {
        return Err(error(Message::verbatim(git_said(&init))));
    }
    let url = Repository::open(worktree_path)?
        .config()?
        .get_string(&format!("submodule.{name}.url"))
        .ok();
    let args = [
        options,
        &[
            "--literal-pathspecs",
            "submodule",
            "update",
            "--init",
            "--recursive",
            "--",
            path,
        ],
    ]
    .concat();
    run_git_network_command_to(worktree_path, &args, url, &OperationCancel::default())?;
    Ok(())
}

/// [`update_submodule`] for the submodule called `name`, or for all of them.
/// One that fails does not keep the others from being updated.
fn update_submodules(worktree_path: &Path, name: Option<&str>, options: &[&str]) -> Result<()> {
    let wanted: Vec<SubmoduleInfo> = compute_submodules(&Repository::open(worktree_path)?)?
        .into_iter()
        .filter(|submodule| name.is_none_or(|name| submodule.name == name))
        .collect();
    if let (Some(name), true) = (name, wanted.is_empty()) {
        return Err(error(msg!("git.error.no_submodule", name = name)));
    }
    let mut failures: Vec<(String, anyhow::Error)> = wanted
        .into_iter()
        .filter_map(|submodule| {
            update_submodule(worktree_path, &submodule.name, &submodule.path, options)
                .err()
                .map(|error| (submodule.name, error))
        })
        .collect();
    match failures.len() {
        0 => Ok(()),
        // On its own it keeps its cause, which may be credentials to set up.
        1 => Err(failures.remove(0).1),
        _ => Err(error(Message::verbatim(
            failures
                .iter()
                .map(|(name, error)| format!("{name}: {error}"))
                .collect::<Vec<_>>()
                .join("\n"),
        ))),
    }
}

impl GitProject {
    /// The submodules of the checkout at `worktree_path`, read on a background
    /// thread.
    pub fn submodules_async_at(
        &self,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<SubmoduleInfo>>> {
        let worktree_path = worktree_path.to_path_buf();
        cx.background_executor().spawn(async move {
            let repo = Repository::open(&worktree_path).context("Failed to open repository")?;
            compute_submodules(&repo)
        })
    }

    /// Clone, if need be, and check out the submodule `name` of the checkout at
    /// `worktree_path`, or all its submodules, at the commit the checkout
    /// records.
    pub fn submodule_update_at(
        &mut self,
        name: Option<String>,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let kind = GitOperationKind::Submodule;
        let (running, done, failed) = match &name {
            Some(name) => (
                msg!("git.submodule_update.running", name = name),
                msg!("git.submodule_update.done", name = name),
                msg!("git.submodule_update.failed", name = name),
            ),
            None => (
                msg!("git.submodule_update.all_running"),
                msg!("git.submodule_update.all_done"),
                msg!("git.submodule_update.all_failed"),
            ),
        };
        log::info!("{} ({})", running, worktree_path.display());
        let refresh = self.operation_refresh(worktree_path);
        let operation_id = self.begin_operation(kind, running, None, None, cx);
        self.note_operation_worktree(operation_id, worktree_path);
        let worktree_path = worktree_path.to_path_buf();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (result, data) = cx
                .background_executor()
                .spawn(async move {
                    let result = update_submodules(&worktree_path, name.as_deref(), &[]);
                    // Some may have been updated before one failed.
                    (result, refresh.gather())
                })
                .await;

            cx.update(|cx| {
                this.update(cx, |this, cx| {
                    match data {
                        Ok(data) => this.apply_operation_refresh(data, cx),
                        Err(e) => log::warn!("refresh after updating submodules failed: {e:#}"),
                    }
                    match &result {
                        Ok(()) => {
                            this.complete_op(operation_id, kind, done, (None, None, None), cx)
                        }
                        Err(e) => this.fail_op_with_error(
                            operation_id,
                            kind,
                            failed,
                            e,
                            (None, None, false),
                            cx,
                        ),
                    }
                    cx.emit(GitProjectEvent::RepositoryChanged);
                    cx.notify();
                    result
                })
            })?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    /// git refuses to clone a submodule from a local path otherwise.
    const LOCAL_CLONES: &[&str] = &["-c", "protocol.file.allow=always"];

    fn git(repo: &TempRepo, args: &[&str]) {
        let output = git_output(repo.path(), args).unwrap();
        assert!(output.status.success(), "{}", git_said(&output));
    }

    /// A clone of a repository whose submodules `one` and `two` are at `libs/`
    /// and not initialised, and the source of `one`.
    fn uninitialised() -> (tempfile::TempDir, PathBuf, TempRepo) {
        let one = TempRepo::init();
        one.commit_file("one.txt", "one", "one");
        let two = TempRepo::init();
        two.commit_file("two.txt", "two", "two");
        let outer = TempRepo::init();
        outer.commit_file("a.txt", "a", "init");
        for (source, path) in [(&one, "libs/one"), (&two, "libs/two")] {
            let source = source.path().to_string_lossy().replace('\\', "/");
            git(
                &outer,
                &[LOCAL_CLONES, &["submodule", "add", &source, path]].concat(),
            );
        }
        git(&outer, &["commit", "-m", "add submodules"]);

        let dir = tempfile::TempDir::new().unwrap();
        let clone = dir.path().join("clone");
        git(&outer, &["clone", ".", &clone.to_string_lossy()]);
        // `two` can no longer be cloned.
        drop(two);
        (dir, clone, one)
    }

    #[test]
    fn updating_a_submodule_clones_and_checks_it_out() {
        let (_dir, clone, _source) = uninitialised();
        let state = || compute_submodules(&Repository::open(&clone).unwrap()).unwrap();
        assert!(state().iter().all(|submodule| !submodule.is_initialized));

        update_submodules(&clone, Some("libs/one"), LOCAL_CLONES).unwrap();

        assert_eq!(
            std::fs::read_to_string(clone.join("libs/one/one.txt")).unwrap(),
            "one"
        );
        let after = state();
        let status = |name: &str| after.iter().find(|s| s.name == name).unwrap().status();
        assert_eq!(status("libs/one"), "up to date");
        assert_eq!(status("libs/two"), "not initialized");
    }

    #[test]
    fn one_submodule_failing_does_not_stop_the_others() {
        let (_dir, clone, _source) = uninitialised();
        let error = update_submodules(&clone, None, LOCAL_CLONES).unwrap_err();
        assert!(error.to_string().contains("libs/two"), "{error}");
        assert!(clone.join("libs/one/one.txt").exists());
    }

    #[test]
    fn an_unknown_submodule_is_an_error() {
        let (_dir, clone, _source) = uninitialised();
        assert!(update_submodules(&clone, Some("nope"), LOCAL_CLONES).is_err());
    }

    fn make_submodule(
        is_initialized: bool,
        head_oid: Option<&str>,
        workdir_oid: Option<&str>,
    ) -> SubmoduleInfo {
        SubmoduleInfo {
            name: "test-sub".to_string(),
            path: std::path::PathBuf::from("libs/test-sub"),
            url: "https://example.com/repo".to_string(),
            branch: None,
            head_oid: head_oid.map(String::from),
            index_oid: None,
            workdir_oid: workdir_oid.map(String::from),
            is_initialized,
        }
    }

    #[test]
    fn status_not_initialized() {
        let sub = make_submodule(false, Some("abc123"), Some("abc123"));
        assert_eq!(sub.status(), "not initialized");
    }

    #[test]
    fn status_up_to_date() {
        let sub = make_submodule(true, Some("abc123"), Some("abc123"));
        assert_eq!(sub.status(), "up to date");
    }

    #[test]
    fn status_modified_head_differs_from_workdir() {
        let sub = make_submodule(true, Some("abc123"), Some("def456"));
        assert_eq!(sub.status(), "modified");
    }

    #[test]
    fn status_not_checked_out_has_head_no_workdir() {
        let sub = make_submodule(true, Some("abc123"), None);
        assert_eq!(sub.status(), "not checked out");
    }

    #[test]
    fn status_no_commit() {
        let sub = make_submodule(true, None, None);
        assert_eq!(sub.status(), "no commit");
    }

    #[test]
    fn status_no_commit_with_workdir() {
        // Even with a workdir OID, if there's no head OID, it's "no commit"
        let sub = make_submodule(true, None, Some("def456"));
        assert_eq!(sub.status(), "no commit");
    }
}
