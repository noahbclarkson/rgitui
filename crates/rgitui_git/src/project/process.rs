//! Child processes an operation can be stopped in the middle of: a commit's
//! hooks, and the git commands that talk to a remote.
//!
//! Each runs in a session of its own (a job on Windows), so stopping it
//! reaches every process it started, and so none of them can wait for an
//! answer on the terminal rgitui was started from: with no terminal, ssh asks
//! through the user's askpass program or fails.

use anyhow::Result;
use parking_lot::Mutex;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(unix)]
use std::time::{Duration, Instant};

/// How long a process asked to stop may take to tidy up (git removes its lock
/// and temporary files) before it is killed.
#[cfg(unix)]
const STOP_GRACE: Duration = Duration::from_secs(2);

/// Stops the processes of one operation from another thread.
///
/// The operation keeps one clone and gives what runs its processes another.
/// Cancelling stops the process running at that moment, with everything it
/// started, and every process asked to run afterwards does not start.
#[derive(Clone, Default)]
pub(crate) struct OperationCancel(Arc<CancelState>);

#[derive(Default)]
struct CancelState {
    cancelled: AtomicBool,
    /// Set once what is left to do must not be cut short.
    sealed: AtomicBool,
    /// The process running now, if one is.
    running: Mutex<Option<Arc<ManagedProcess>>>,
}

impl OperationCancel {
    /// Cancel: stop the running process, if any, and refuse to start another.
    /// Returns at once; stopping it happens on a thread of its own, since it
    /// may start a process and waits a moment. Does nothing once sealed.
    pub(crate) fn cancel(&self) {
        let running = self.0.running.lock();
        if self.0.sealed.load(Ordering::SeqCst) {
            return;
        }
        self.0.cancelled.store(true, Ordering::SeqCst);
        if let Some(process) = running.clone() {
            std::thread::spawn(move || process.stop());
        }
    }

    /// Let the operation run to its end from here on: a pull that has started
    /// to change the working tree would leave it half changed.
    pub(crate) fn seal(&self) {
        let _running = self.0.running.lock();
        self.0.sealed.store(true, Ordering::SeqCst);
    }

    /// Whether [`Self::cancel`] still stops the operation.
    pub(crate) fn can_cancel(&self) -> bool {
        !self.is_cancelled() && !self.0.sealed.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.0.running.lock().is_some()
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    /// Record `process` as the running one. False when the operation was
    /// cancelled before it could be recorded: the caller stops it itself.
    fn begin(&self, process: Arc<ManagedProcess>) -> bool {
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

/// A started process, as something that can be stopped with everything it
/// started. `git` runs ssh, a credential helper or a hook's script, and those
/// run more, so killing `git` alone would leave them running.
struct ManagedProcess {
    pid: u32,
    /// Set once the process ended and what it printed was read.
    ended: AtomicBool,
    /// On Windows, a job object the process was put in as soon as it started:
    /// the processes Git's sh starts for a script are not its children in
    /// the process tree, so only the job reaches them all.
    #[cfg(windows)]
    job: Option<windows_job::Job>,
}

impl ManagedProcess {
    /// Run `cmd` as a process that can be stopped whole. Elsewhere than on
    /// Windows it leads a session, and so a process group, of its own.
    fn spawn(mut cmd: Command) -> std::io::Result<(Child, Arc<Self>)> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: the closure runs in the forked child before exec and
            // only makes one async-signal-safe call.
            unsafe {
                cmd.pre_exec(|| match libc::setsid() {
                    -1 => Err(std::io::Error::last_os_error()),
                    _ => Ok(()),
                });
            }
        }
        let child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let process = Self {
            pid: child.id(),
            ended: AtomicBool::new(false),
            #[cfg(windows)]
            job: windows_job::Job::holding(&child),
        };
        Ok((child, Arc::new(process)))
    }

    /// Ask the process and everything it started to end, and kill what has
    /// not after [`STOP_GRACE`]. Windows has no way to ask.
    fn stop(&self) {
        #[cfg(windows)]
        {
            if self.job.as_ref().is_some_and(windows_job::Job::terminate) {
                return;
            }
        }
        #[cfg(unix)]
        {
            signal_group(self.pid, "-TERM");
            let deadline = Instant::now() + STOP_GRACE;
            while Instant::now() < deadline {
                if self.ended.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        kill_process_tree(self.pid);
    }
}

/// Kill process `pid` and its descendants with the system's own tool.
#[cfg(windows)]
fn kill_process_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    let status = Command::new("taskkill")
        .creation_flags(0x08000000)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if let Err(error) = status {
        log::warn!("Could not stop process {pid}: {error}");
    }
}

/// Kill process `pid` and everything it started.
#[cfg(unix)]
fn kill_process_tree(pid: u32) {
    signal_group(pid, "-KILL");
}

/// Send `signal` to the process group `pid` leads.
#[cfg(unix)]
fn signal_group(pid: u32, signal: &str) {
    let status = Command::new("kill")
        .args([signal, "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if let Err(error) = status {
        log::warn!("Could not stop process {pid}: {error}");
    }
}

#[cfg(windows)]
mod windows_job {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };

    /// A job object holding one process and every process it starts. Closing it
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
pub(crate) fn output_unless_cancelled(
    cmd: Command,
    cancel: &OperationCancel,
) -> Result<Option<Output>> {
    let output = run(cmd, cancel, Child::wait_with_output)?;
    Ok(output.filter(|_| !cancel.is_cancelled()))
}

/// Run a git command that talks to a remote and collect what it printed, or
/// `None` when `cancel` stopped it. One that finished before it could be
/// stopped counts as finished: what it did on the remote has been done.
///
/// `seal_at` seals `cancel` once a line git prints as progress starts with it.
pub(crate) fn network_output(
    cmd: Command,
    cancel: &OperationCancel,
    seal_at: Option<&str>,
) -> Result<Option<Output>> {
    let output = match seal_at {
        None => run(cmd, cancel, Child::wait_with_output)?,
        Some(mark) => run(cmd, cancel, |child| collect_sealing(child, cancel, mark))?,
    };
    Ok(output.filter(|output| output.status.success() || !cancel.is_cancelled()))
}

/// [`Child::wait_with_output`], sealing `cancel` at a line of standard error
/// that starts with `mark`.
fn collect_sealing(
    mut child: Child,
    cancel: &OperationCancel,
    mark: &str,
) -> std::io::Result<Output> {
    let stdout = child.stdout.take();
    let stdout = std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut pipe) = stdout {
            pipe.read_to_end(&mut text)?;
        }
        std::io::Result::Ok(text)
    });
    let mut stderr = Vec::new();
    if let Some(pipe) = child.stderr.take() {
        let mut lines = BufReader::new(pipe);
        loop {
            let start = stderr.len();
            if lines.read_until(b'\n', &mut stderr)? == 0 {
                break;
            }
            if stderr[start..].starts_with(mark.as_bytes()) {
                cancel.seal();
            }
        }
    }
    let status = child.wait()?;
    let stdout = stdout
        .join()
        .map_err(|_| std::io::Error::other("the reader thread panicked"))??;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Run `cmd` where `cancel` can stop it; `None` when it was cancelled before
/// it could start.
fn run(
    cmd: Command,
    cancel: &OperationCancel,
    collect: impl FnOnce(Child) -> std::io::Result<Output>,
) -> Result<Option<Output>> {
    if cancel.is_cancelled() {
        return Ok(None);
    }
    let (child, process) = ManagedProcess::spawn(cmd)?;
    if !cancel.begin(process.clone()) {
        let process = process.clone();
        std::thread::spawn(move || process.stop());
    }
    let output = collect(child);
    process.ended.store(true, Ordering::SeqCst);
    cancel.end();
    Ok(Some(output?))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    /// Cancels as soon as `cancel` has a process running.
    fn cancel_once_running(cancel: &OperationCancel) -> std::thread::JoinHandle<()> {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !cancel.is_running() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            cancel.cancel();
        })
    }

    #[test]
    fn a_process_that_ignores_being_asked_is_killed() {
        let cancel = OperationCancel::default();
        let started = Instant::now();
        let stopper = cancel_once_running(&cancel);
        let output =
            output_unless_cancelled(sh("trap '' TERM; sleep 30 & wait; sleep 30"), &cancel)
                .unwrap();
        stopper.join().unwrap();
        assert!(output.is_none());
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn a_sealed_operation_runs_to_its_end() {
        let cancel = OperationCancel::default();
        let watcher = {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                while cancel.can_cancel() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                cancel.cancel();
            })
        };
        let output = network_output(
            sh("echo 'From /somewhere' >&2; sleep 0.3; echo done"),
            &cancel,
            Some("From "),
        )
        .unwrap()
        .expect("not cancelled");
        watcher.join().unwrap();
        assert!(!cancel.is_cancelled());
        assert_eq!(output.stdout, b"done\n");
        assert_eq!(output.stderr, b"From /somewhere\n");
    }

    #[test]
    fn a_process_has_no_terminal_to_wait_on() {
        let output = output_unless_cancelled(
            sh("if (: </dev/tty) 2>/dev/null; then echo yes; else echo no; fi"),
            &OperationCancel::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(output.stdout, b"no\n");
    }
}
