//! Running the repository's git hooks around the commits rgitui writes.
//!
//! Commits are created through libgit2, which runs no hooks, so they are run
//! here around it the way `git commit` and `git merge` run them. Git runs each
//! one itself (`git hook run`, git 2.36+), which takes care of
//! `core.hooksPath`, the shell a hook script needs on Windows, and the
//! environment hooks expect. With an older git the hook file is run directly.
//!
//! Which hooks run, and with which arguments, is [`CommitHookPlan`]'s
//! business, kept pure so it can be tested without a repository.
//!
//! A hook can be slow (a test suite in `pre-commit`), so an operation may hand
//! [`Hooks`] a [`HookCancel`]: cancelling it kills the hook that is running,
//! with every process it started, and keeps any later hook from starting.

use anyhow::{Context as _, Result};
use git2::Repository;
use parking_lot::Mutex;
use rgitui_i18n::{msg, Message};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::failure::{failure, OperationFailure};
use super::messages::error;

/// Which kind of commit is being written, as far as hooks are concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommitHookKind {
    /// `git commit -m` (also with `--amend`, and while concluding a merge
    /// with a message of the user's own).
    Commit,
    /// `git merge --continue`: a commit with the message git stored in
    /// `MERGE_MSG`.
    ConcludeMerge,
    /// The commit `git merge` writes itself when a merge has no conflicts.
    AutoMerge,
}

/// The hooks git runs for one commit, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommitHookPlan {
    /// Runs before anything is written; may change the index. Skipped by
    /// `--no-verify`.
    pub pre: Option<&'static str>,
    /// `prepare-commit-msg`'s second argument: where the message came from.
    /// Runs even with `--no-verify`.
    pub message_source: &'static str,
    /// Whether `commit-msg` runs. Skipped by `--no-verify`.
    pub verify_message: bool,
    /// Runs once the commit exists and cannot undo it, with its arguments.
    pub post: (&'static str, &'static [&'static str]),
}

impl CommitHookPlan {
    pub(crate) fn new(kind: CommitHookKind, skip_verification: bool) -> Self {
        let verify = !skip_verification;
        match kind {
            CommitHookKind::Commit => Self {
                pre: verify.then_some("pre-commit"),
                message_source: "message",
                verify_message: verify,
                post: ("post-commit", &[]),
            },
            CommitHookKind::ConcludeMerge => Self {
                pre: verify.then_some("pre-commit"),
                message_source: "merge",
                verify_message: verify,
                post: ("post-commit", &[]),
            },
            CommitHookKind::AutoMerge => Self {
                pre: verify.then_some("pre-merge-commit"),
                message_source: "merge",
                verify_message: verify,
                post: ("post-merge", &["0"]),
            },
        }
    }
}

/// How a hook ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HookRun {
    /// The repository has no such hook.
    NotInstalled,
    Passed,
    Failed {
        output: String,
    },
}

/// Stops the hooks of one operation from another thread.
///
/// The operation keeps one clone and gives [`Hooks`] another. Cancelling
/// kills the hook running at that moment, with everything it started, and
/// every hook asked to run afterwards fails without starting.
#[derive(Clone, Default)]
pub(crate) struct HookCancel(Arc<CancelState>);

#[derive(Default)]
struct CancelState {
    cancelled: AtomicBool,
    /// The hook running now, if one is.
    running: Mutex<Option<Arc<HookProcess>>>,
}

impl HookCancel {
    /// Cancel: kill the running hook, if any, and refuse to start another.
    /// Returns at once; the kill itself runs on a thread of its own, since it
    /// may start a process.
    pub(crate) fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        if let Some(process) = self.0.running.lock().clone() {
            std::thread::spawn(move || process.kill());
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    /// Record `process` as the running hook. False when the operation was
    /// cancelled before it could be recorded: the caller kills it itself.
    fn begin(&self, process: Arc<HookProcess>) -> bool {
        let mut running = self.0.running.lock();
        // Checked under the lock `cancel` takes after setting the flag, so
        // either this sees the flag or `cancel` sees the process.
        if self.is_cancelled() {
            return false;
        }
        *running = Some(process);
        true
    }

    fn end(&self) {
        *self.0.running.lock() = None;
    }
}

/// A started hook, as something that can be killed with everything it
/// started. A hook runs as `git hook run` → `sh` → the script and whatever
/// the script runs, so killing `git` alone would leave the script running.
struct HookProcess {
    pid: u32,
    /// On Windows, a job object the hook was put in as soon as it started:
    /// the processes Git's sh starts for a script are not its children in
    /// the process tree, so only the job reaches them all.
    #[cfg(windows)]
    job: Option<windows_job::Job>,
}

impl HookProcess {
    /// Run `cmd` as a hook that can be killed whole. Elsewhere than Windows
    /// it leads a process group of its own, which the kill then reaches.
    fn spawn(mut cmd: Command) -> std::io::Result<(std::process::Child, Arc<Self>)> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let process = Self {
            pid: child.id(),
            #[cfg(windows)]
            job: windows_job::Job::holding(&child),
        };
        Ok((child, Arc::new(process)))
    }

    fn kill(&self) {
        #[cfg(windows)]
        if self.job.as_ref().is_some_and(windows_job::Job::terminate) {
            return;
        }
        kill_process_tree(self.pid);
    }
}

/// Kill process `pid` and its descendants with the system's own tool: the
/// fallback when the hook could not be put in a job.
fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    let status = {
        use std::os::windows::process::CommandExt;
        Command::new("taskkill")
            .creation_flags(0x08000000)
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    };
    // The hook was started as the leader of its own process group, so the
    // negative id reaches the whole group.
    #[cfg(not(windows))]
    let status = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if let Err(error) = status {
        log::warn!("Could not stop hook process {pid}: {error}");
    }
}

#[cfg(windows)]
mod windows_job {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };

    /// A job object holding one hook and every process it starts. Closing it
    /// leaves them running; only [`Job::terminate`] stops them.
    pub(super) struct Job(HANDLE);

    // SAFETY: a job object handle is a kernel handle, valid on any thread,
    // and the job is only terminated and closed through it.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// A new job holding `child`, or `None` when the system refuses.
        pub(super) fn holding(child: &std::process::Child) -> Option<Self> {
            // SAFETY: the job handle is checked before use and owned by the
            // returned `Job`; the process handle is borrowed from `child`,
            // which outlives the call.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let job = Self(handle);
                if AssignProcessToJobObject(handle, child.as_raw_handle() as HANDLE) == 0 {
                    return None;
                }
                Some(job)
            }
        }

        /// Kill every process in the job. False if the system refused.
        pub(super) fn terminate(&self) -> bool {
            // SAFETY: `self.0` is a job handle this `Job` owns.
            unsafe { TerminateJobObject(self.0, 1) != 0 }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a job handle this `Job` owns, closed once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Run `cmd` to the end and collect what it printed, or `None` when `cancel`
/// fired first or while it ran. Runs on the calling thread: call it from the
/// background.
fn output_unless_cancelled(cmd: Command, cancel: &HookCancel) -> Result<Option<Output>> {
    if cancel.is_cancelled() {
        return Ok(None);
    }
    let (child, process) = HookProcess::spawn(cmd)?;
    if !cancel.begin(process.clone()) {
        process.kill();
        // Reaped so it does not linger; what it printed is not wanted.
        let _ = child.wait_with_output();
        return Ok(None);
    }
    let output = child.wait_with_output();
    cancel.end();
    if cancel.is_cancelled() {
        return Ok(None);
    }
    Ok(Some(output?))
}

/// A repository's hooks.
pub(crate) struct Hooks {
    /// Where hooks run: the top of the working tree.
    worktree: PathBuf,
    /// This worktree's git directory, where the message file goes.
    git_dir: PathBuf,
    dir: PathBuf,
    /// Stops the hooks part-way; never fires unless the operation was given
    /// one with [`Self::cancelled_by`].
    cancel: HookCancel,
}

impl Hooks {
    pub(crate) fn for_repo(repo: &Repository) -> Result<Self> {
        let git_dir = repo.path().to_path_buf();
        let worktree = repo
            .workdir()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| git_dir.clone());
        // A relative `core.hooksPath` is taken from where hooks run.
        let dir = match repo.config()?.get_path("core.hooksPath") {
            Ok(path) if path.is_absolute() => path,
            Ok(path) => worktree.join(path),
            Err(_) => repo.commondir().join("hooks"),
        };
        Ok(Self {
            worktree,
            git_dir,
            dir,
            cancel: HookCancel::default(),
        })
    }

    /// Let `cancel` stop these hooks: the one running is killed and no
    /// further one starts.
    pub(crate) fn cancelled_by(mut self, cancel: &HookCancel) -> Self {
        self.cancel = cancel.clone();
        self
    }

    /// The hook's file, when it is installed in a form git would run.
    fn hook_file(&self, name: &str) -> Option<PathBuf> {
        let path = self.dir.join(name);
        if is_runnable(&path) {
            return Some(path);
        }
        // Git for Windows also finds `name.exe`.
        let exe = self.dir.join(format!("{name}.exe"));
        (cfg!(windows) && exe.is_file()).then_some(exe)
    }

    /// Run hook `name` with `args`, from the top of the working tree.
    pub(crate) fn run(&self, name: &str, args: &[&str]) -> Result<HookRun> {
        let Some(file) = self.hook_file(name) else {
            return Ok(HookRun::NotInstalled);
        };
        let cancelled = || error(msg!("git.hook.cancelled", hook = name));
        let mut git = hook_command(super::git_command(), &self.worktree);
        git.args(["hook", "run", "--ignore-missing", name, "--"])
            .args(args);
        let Some(output) = output_unless_cancelled(git, &self.cancel)
            .with_context(|| format!("Failed to run the {name} hook"))?
        else {
            return Err(cancelled());
        };
        let output = if git_lacks_hook_command(&output) {
            let file_command = hook_file_command(&file, &self.worktree, args)
                .with_context(|| format!("Failed to run the {name} hook"))?;
            output_unless_cancelled(file_command, &self.cancel)
                .with_context(|| format!("Failed to run the {name} hook"))?
                .ok_or_else(cancelled)?
        } else {
            output
        };
        let text = combined_output(&output);
        Ok(if output.status.success() {
            if !text.is_empty() {
                log::info!("{name} hook: {text}");
            }
            HookRun::Passed
        } else {
            HookRun::Failed { output: text }
        })
    }

    /// Run a hook that may stop the operation: a failure becomes a typed
    /// [`OperationFailure::HookRejected`] whose text is what the hook printed.
    pub(crate) fn run_gate(&self, name: &str, args: &[&str]) -> Result<()> {
        match self.run(name, args)? {
            HookRun::NotInstalled | HookRun::Passed => Ok(()),
            HookRun::Failed { output } => Err(failure(
                OperationFailure::HookRejected {
                    hook: name.to_string(),
                },
                if output.is_empty() {
                    msg!("git.hook.failed_silently", hook = name)
                } else {
                    Message::verbatim(output)
                },
            )),
        }
    }

    /// Run a hook that cannot undo what happened; a failure is only logged.
    pub(crate) fn run_after(&self, name: &str, args: &[&str]) {
        match self.run(name, args) {
            Ok(HookRun::Failed { output }) => log::warn!("{name} hook failed: {output}"),
            Err(error) => log::warn!("{name} hook could not run: {error:#}"),
            Ok(HookRun::NotInstalled | HookRun::Passed) => {}
        }
    }

    /// Run the pre-commit (or pre-merge-commit) hook the plan calls for.
    pub(crate) fn run_pre(&self, plan: &CommitHookPlan) -> Result<()> {
        match plan.pre {
            Some(name) => self.run_gate(name, &[]),
            None => Ok(()),
        }
    }

    /// Put `message` through `prepare-commit-msg` and `commit-msg`, as the
    /// plan says, returning the message to commit.
    ///
    /// With a hook installed the message is written to `COMMIT_EDITMSG` and
    /// the hook may rewrite it. Either way it is tidied as `git commit -m`
    /// tidies a message, and one with nothing in it is refused.
    pub(crate) fn run_message_hooks(&self, plan: &CommitHookPlan, message: &str) -> Result<String> {
        let prepare = self.hook_file("prepare-commit-msg").is_some();
        let verify = plan.verify_message && self.hook_file("commit-msg").is_some();
        if git2::message_prettify(message, None)?.trim().is_empty() && !prepare {
            return Err(error(msg!("git.error.empty_message")));
        }
        if !prepare && !verify {
            return Ok(git2::message_prettify(message, None)?);
        }

        let file = self.git_dir.join("COMMIT_EDITMSG");
        std::fs::write(&file, message)
            .with_context(|| format!("Could not write {}", file.display()))?;
        let file_arg = file.to_string_lossy().into_owned();
        if prepare {
            self.run_gate("prepare-commit-msg", &[&file_arg, plan.message_source])?;
        }
        if verify {
            self.run_gate("commit-msg", &[&file_arg])?;
        }
        let edited = std::fs::read_to_string(&file)
            .with_context(|| format!("Could not read {}", file.display()))?;
        let cleaned = git2::message_prettify(edited, None)?;
        if cleaned.trim().is_empty() {
            return Err(error(msg!("git.hook.empty_message")));
        }
        Ok(cleaned)
    }

    /// Run the hook the plan runs once the commit exists.
    pub(crate) fn run_post(&self, plan: &CommitHookPlan) {
        self.run_after(plan.post.0, plan.post.1);
    }
}

fn hook_command(mut cmd: Command, worktree: &Path) -> Command {
    // Nothing a hook opens can be answered: there is no terminal and no
    // editor. `:` is what git itself sets when a commit is not edited.
    cmd.current_dir(worktree)
        .env("GIT_EDITOR", ":")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    cmd
}

/// Whether git is older than `git hook` (2.36).
fn git_lacks_hook_command(output: &Output) -> bool {
    !output.status.success()
        && String::from_utf8_lossy(&output.stderr).contains("'hook' is not a git command")
}

/// The command that runs a hook file without `git hook`, for git older than
/// 2.36.
fn hook_file_command(file: &Path, worktree: &Path, args: &[&str]) -> Result<Command> {
    #[cfg(windows)]
    let program = {
        use std::os::windows::process::CommandExt;
        // Hooks are shell scripts; on Windows only Git's own sh runs them.
        let mut sh = Command::new(git_sh().context("Git's sh was not found")?);
        sh.creation_flags(0x08000000).arg(file);
        sh
    };
    #[cfg(not(windows))]
    let program = Command::new(file);
    let mut cmd = hook_command(program, worktree);
    cmd.args(args);
    Ok(cmd)
}

/// `sh.exe` from the Git for Windows installation the `git` on `PATH` is.
#[cfg(windows)]
fn git_sh() -> Option<PathBuf> {
    let output = super::git_command().arg("--exec-path").output().ok()?;
    let exec_path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    // `<prefix>/mingw64/libexec/git-core` → `<prefix>/bin/sh.exe`.
    exec_path
        .ancestors()
        .skip(3)
        .take(2)
        .map(|prefix| prefix.join("bin").join("sh.exe"))
        .find(|sh| sh.is_file())
}

fn combined_output(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    [stderr.trim(), stdout.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(unix)]
fn is_runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_runnable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
pub(crate) mod test_hooks {
    use std::path::Path;

    /// Install `script` as hook `name` in the repository at `repo`, and pin
    /// `core.hooksPath` there so a global hooks path on the machine running
    /// the tests cannot hide it.
    pub(crate) fn install(repo: &Path, name: &str, script: &str) {
        let dir = repo.join(".git").join("hooks");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let config_repo = git2::Repository::open(repo).unwrap();
        config_repo
            .config()
            .unwrap()
            .set_str("core.hooksPath", &dir.to_string_lossy())
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::test_hooks::install;
    use super::*;
    use crate::OperationFailure;
    use rgitui_test_support::TempRepo;

    fn hooks(repo: &TempRepo) -> Hooks {
        Hooks::for_repo(&Repository::open(repo.path()).unwrap()).unwrap()
    }

    #[test]
    fn no_verify_skips_the_verification_hooks_only() {
        let plan = CommitHookPlan::new(CommitHookKind::Commit, true);
        assert_eq!(plan.pre, None);
        assert!(!plan.verify_message);
        // prepare-commit-msg and post-commit still run, as with git.
        assert_eq!(plan.message_source, "message");
        assert_eq!(plan.post, ("post-commit", &[][..]));
    }

    #[test]
    fn a_merge_commit_runs_the_merge_hooks() {
        let plan = CommitHookPlan::new(CommitHookKind::AutoMerge, false);
        assert_eq!(plan.pre, Some("pre-merge-commit"));
        assert_eq!(plan.message_source, "merge");
        assert_eq!(plan.post, ("post-merge", &["0"][..]));

        let plan = CommitHookPlan::new(CommitHookKind::ConcludeMerge, false);
        assert_eq!(plan.pre, Some("pre-commit"));
        assert_eq!(plan.message_source, "merge");
    }

    #[test]
    fn a_missing_hook_is_not_run() {
        let repo = TempRepo::init();
        install(repo.path(), "post-commit", "exit 0");
        assert_eq!(
            hooks(&repo).run("pre-commit", &[]).unwrap(),
            HookRun::NotInstalled
        );
    }

    #[test]
    fn a_failing_gate_reports_the_hook_and_its_output() {
        let repo = TempRepo::init();
        install(
            repo.path(),
            "pre-commit",
            "echo 'lint: 3 problems' >&2\nexit 1",
        );
        let error = hooks(&repo).run_gate("pre-commit", &[]).unwrap_err();
        assert_eq!(
            super::super::failure::failure_of(&error),
            Some(OperationFailure::HookRejected {
                hook: "pre-commit".into()
            })
        );
        assert!(error.to_string().contains("lint: 3 problems"), "{error}");
    }

    #[test]
    fn a_silent_failure_still_says_which_hook() {
        let repo = TempRepo::init();
        install(repo.path(), "pre-commit", "exit 3");
        let error = hooks(&repo).run_gate("pre-commit", &[]).unwrap_err();
        assert!(error.to_string().contains("pre-commit"), "{error}");
    }

    #[test]
    fn message_hooks_can_rewrite_the_message() {
        let repo = TempRepo::init();
        install(
            repo.path(),
            "prepare-commit-msg",
            "test \"$2\" = message || exit 1\nprintf '\\n\\nprepared\\n' >> \"$1\"",
        );
        install(
            repo.path(),
            "commit-msg",
            "sed 's/^wip/WIP/' \"$1\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"",
        );
        let plan = CommitHookPlan::new(CommitHookKind::Commit, false);
        let message = hooks(&repo)
            .run_message_hooks(&plan, "wip: change")
            .unwrap();
        assert_eq!(message, "WIP: change\n\nprepared\n");
    }

    #[test]
    fn without_message_hooks_the_message_is_only_tidied() {
        let repo = TempRepo::init();
        let plan = CommitHookPlan::new(CommitHookKind::Commit, false);
        assert_eq!(
            hooks(&repo)
                .run_message_hooks(&plan, "  as typed  \n\n\nbody")
                .unwrap(),
            "  as typed\n\nbody\n"
        );
    }

    #[test]
    fn a_hook_that_empties_the_message_stops_the_commit() {
        let repo = TempRepo::init();
        install(repo.path(), "commit-msg", ": > \"$1\"");
        let plan = CommitHookPlan::new(CommitHookKind::Commit, false);
        assert!(hooks(&repo).run_message_hooks(&plan, "message").is_err());
    }

    #[test]
    fn a_cancelled_operation_starts_no_hook() {
        let repo = TempRepo::init();
        install(repo.path(), "pre-commit", "touch ran");
        let cancel = HookCancel::default();
        cancel.cancel();
        let error = hooks(&repo)
            .cancelled_by(&cancel)
            .run_gate("pre-commit", &[])
            .unwrap_err();
        assert!(error.to_string().contains("pre-commit"), "{error}");
        assert!(!repo.path().join("ran").exists());
    }

    #[test]
    fn cancelling_kills_the_running_hook() {
        let repo = TempRepo::init();
        install(repo.path(), "pre-commit", "sleep 30\ntouch finished");
        let cancel = HookCancel::default();
        let canceller = cancel.clone();
        let started = std::time::Instant::now();
        let stopper = std::thread::spawn(move || {
            // Cancel once the hook is running, giving up after a while so a
            // hook that never starts fails the assertions instead of hanging.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while canceller.0.running.lock().is_none() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            canceller.cancel();
        });
        let result = hooks(&repo)
            .cancelled_by(&cancel)
            .run_gate("pre-commit", &[]);
        stopper.join().unwrap();
        assert!(result.is_err());
        assert!(cancel.is_cancelled());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(25),
            "the hook ran to the end: {:?}",
            started.elapsed()
        );
        assert!(!repo.path().join("finished").exists());
    }

    #[test]
    fn a_hook_runs_to_the_end_when_nothing_cancels_it() {
        let repo = TempRepo::init();
        install(repo.path(), "pre-commit", "touch ran");
        let cancel = HookCancel::default();
        hooks(&repo)
            .cancelled_by(&cancel)
            .run_gate("pre-commit", &[])
            .unwrap();
        assert!(repo.path().join("ran").exists());
        assert!(!cancel.is_cancelled());
    }

    #[test]
    fn a_relative_hooks_path_is_taken_from_the_working_tree() {
        let repo = TempRepo::init();
        std::fs::create_dir_all(repo.path().join("tools/hooks")).unwrap();
        repo.repo()
            .config()
            .unwrap()
            .set_str("core.hooksPath", "tools/hooks")
            .unwrap();
        let hooks = hooks(&repo);
        assert_eq!(
            hooks.dir.canonicalize().unwrap(),
            repo.path().join("tools/hooks").canonicalize().unwrap()
        );
    }
}
