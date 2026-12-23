//! How the outcome of a git operation is told to the user.
//!
//! One outcome has one place. A failure in the repository on screen is a banner
//! with what can be done about it; one that has nothing to offer, such as a
//! stage that failed, or that happened in a repository behind, is a toast. An
//! operation that stopped on conflicts has not failed at all: the banner of the
//! operation in progress says so, with Continue, Skip and Abort. The status bar
//! names the outcome beside any of them, without its details.

use gpui::{Context, Entity};
use rgitui_git::{
    GitOperationKind, GitOperationState, GitOperationUpdate, GitProject, OperationFailure,
};
use rgitui_i18n::{msg, t, Message};

use crate::ToastKind;

use super::state::{FailureToast, TabOperations};
use super::{OperationOutput, Workspace};

/// Where a failure is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FailureSurface {
    /// The banner of the operation in progress, which already says it.
    InProgressBanner,
    /// The failure banner.
    Banner,
    Toast,
}

/// Where the failure in `update` is shown. `in_view` is whether the checkout it
/// happened in is the one on screen.
pub(super) fn failure_surface(update: &GitOperationUpdate, in_view: bool) -> FailureSurface {
    if !in_view {
        FailureSurface::Toast
    } else if stopped_on_conflict(update) {
        FailureSurface::InProgressBanner
    } else if has_banner(update) {
        FailureSurface::Banner
    } else {
        FailureSurface::Toast
    }
}

/// Whether the operation is waiting for conflicts to be resolved.
fn stopped_on_conflict(update: &GitOperationUpdate) -> bool {
    update.failure == Some(OperationFailure::StoppedOnConflict)
}

/// Whether the failure in `update` is worth a banner, which moves the panels
/// down. One about the files being worked on is not: a click on the next file
/// would land on another row.
pub(super) fn has_banner(update: &GitOperationUpdate) -> bool {
    !stopped_on_conflict(update)
        && !matches!(
            update.kind,
            GitOperationKind::Stage
                | GitOperationKind::Unstage
                | GitOperationKind::Discard
                | GitOperationKind::ResolveConflict
                | GitOperationKind::Clean
                | GitOperationKind::ApplyToWorktree
                | GitOperationKind::RevertInWorktree
                | GitOperationKind::Undo
        )
}

/// Whether the success of `kind` goes without a toast: the file moving to the
/// other list says it, and a toast would cover the diff being staged.
fn succeeds_quietly(kind: GitOperationKind) -> bool {
    matches!(kind, GitOperationKind::Stage | GitOperationKind::Unstage)
}

/// The details of a failure, as the banner shows them.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct FailureText {
    /// The line that says why.
    pub reason: String,
    /// Everything git said, when there is more to it than the reason.
    pub full: Option<String>,
}

impl FailureText {
    pub(super) fn of(failure: Option<&OperationFailure>, details: &str) -> Self {
        let full = readable_output(details);
        // Refused credentials and a hook that said no read as a sentence of
        // our own, and what git or the hook printed backs it up. A hook's
        // first line is as a rule only what it was about to check.
        let sentence = match failure {
            Some(OperationFailure::Auth(auth)) => Some(crate::accounts::auth_failure_message(auth)),
            Some(OperationFailure::HookRejected { hook }) => {
                Some(t!("workspace.operation.hook_rejected", hook = hook))
            }
            _ => None,
        };
        if let Some(sentence) = sentence {
            return Self {
                reason: sentence.to_string(),
                full: (!full.is_empty()).then_some(full),
            };
        }
        // Git leads with what it was doing and says why on a line of its own.
        let reason = full
            .lines()
            .find_map(|line| {
                line.strip_prefix("fatal: ")
                    .or_else(|| line.strip_prefix("error: "))
            })
            .or_else(|| full.lines().find(|line| !line.trim().is_empty()))
            .unwrap_or_default()
            .trim()
            .to_string();
        let more = full.lines().filter(|line| !line.trim().is_empty()).count() > 1;
        Self {
            reason,
            full: more.then_some(full),
        }
    }
}

/// Git's output without what is only of use in a terminal: hints naming
/// commands to type, progress that was overwritten as it went, and the error
/// class and code libgit2 puts behind its messages.
pub(super) fn readable_output(output: &str) -> String {
    output
        .lines()
        .filter_map(|line| {
            let written_last = line
                .rsplit('\r')
                .find(|part| !part.trim().is_empty())
                .unwrap_or_default()
                .trim_end();
            let said = written_last
                .strip_prefix("remote: ")
                .unwrap_or(written_last);
            if said.starts_with("hint:") || said.starts_with("Rebasing (") {
                return None;
            }
            Some(match written_last.split_once("; class=") {
                Some((message, codes)) if codes.contains("; code=") => message,
                _ => written_last,
            })
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

impl TabOperations {
    /// Take the toasts of failures that `retired` picks off the record; the
    /// caller dismisses them.
    fn retire_toasts(&mut self, mut retired: impl FnMut(&FailureToast) -> bool) -> Vec<usize> {
        let mut ids = Vec::new();
        self.failure_toasts.retain(|toast| {
            let keep = !retired(toast);
            if !keep {
                ids.push(toast.id);
            }
            keep
        });
        ids
    }

    /// The repository is no longer in the middle of an operation: put away the
    /// failures that were about it. Returns the toasts to dismiss, or `None`
    /// when there was nothing to put away.
    pub(super) fn leave_operation(&mut self) -> Option<Vec<usize>> {
        let banner = self.last_failed_git_operation.is_some() && self.failed_mid_operation;
        if banner {
            self.clear_failure();
        }
        let toasts = self.retire_toasts(|toast| toast.mid_operation);
        (banner || !toasts.is_empty()).then_some(toasts)
    }
}

impl Workspace {
    /// Record the report `update` from `project` and tell the user about it.
    pub(super) fn report_operation(
        &mut self,
        project: &Entity<GitProject>,
        update: &GitOperationUpdate,
        cx: &mut Context<Self>,
    ) {
        // An automatic fetch stays quiet when it works and reports a failure
        // once, not on every interval.
        let announce = self.observe_network_operation(project, update, cx);
        let in_front = self.shows_project(project);

        if let Some(operations) = self.operations_of(project) {
            let shown = operations.last_failed_git_operation.clone();
            operations.note(update);
            if update.state == GitOperationState::Failed && !announce {
                operations.last_failed_git_operation = shown;
            }
            if update.state == GitOperationState::Succeeded {
                let settled = operations.retire_toasts(|toast| update.kind.settles(toast.kind));
                self.dismiss_toasts(settled, cx);
            }
        }

        // Everything kept past this event holds the `Message` and translates it
        // when drawn; only the toasts, which are gone in seconds, are
        // translated here.
        let summary = if in_front {
            update.summary.clone()
        } else {
            msg!(
                "workspace.operation.in_repository",
                repository = project.read(cx).repo_name(),
                message = &update.summary
            )
        };
        match update.state {
            // No toast: the status bar reports the operation while it runs, and
            // the outcome gets one when it finishes.
            GitOperationState::Running => self.set_status_message(summary, cx),
            GitOperationState::Succeeded => {
                if matches!(
                    update.kind,
                    GitOperationKind::Fetch | GitOperationKind::Pull
                ) {
                    self.note_fetched(project);
                }
                self.set_status_message(summary.clone(), cx);
                let toast = announce && !succeeds_quietly(update.kind);
                self.operations.last_success =
                    toast.then(|| (project.read(cx).repo_path().to_path_buf(), summary.clone()));
                if toast {
                    self.show_success(project, update, summary, cx);
                }
            }
            GitOperationState::Failed if announce => {
                self.show_failure(project, update, summary, cx);
            }
            GitOperationState::Failed => {}
            // Stopped on request: said plainly, with no failure banner or
            // retry, since nothing went wrong.
            GitOperationState::Cancelled => {
                self.set_status_message(summary.clone(), cx);
                if announce {
                    self.show_toast(summary.translated(), ToastKind::Info, cx);
                }
            }
        }
    }

    /// Whether `project` is the repository on screen.
    fn shows_project(&self, project: &Entity<GitProject>) -> bool {
        !self.home_shown() && self.active_project() == Some(project)
    }

    /// Take away the banner and the toasts about `kind` failing in `project`:
    /// the dialog the operation was started from says so itself.
    pub(super) fn retire_failure(
        &mut self,
        project: &Entity<GitProject>,
        kind: GitOperationKind,
        cx: &mut Context<Self>,
    ) {
        let toasts = self
            .operations_of(project)
            .map(|operations| {
                if (operations.last_failed_git_operation.as_ref())
                    .is_some_and(|failed| failed.kind == kind)
                {
                    operations.last_failed_git_operation = None;
                }
                operations.retire_toasts(|toast| toast.kind == kind)
            })
            .unwrap_or_default();
        self.dismiss_toasts(toasts, cx);
        cx.notify();
    }

    fn dismiss_toasts(&self, toasts: Vec<usize>, cx: &mut Context<Self>) {
        if toasts.is_empty() {
            return;
        }
        self.toast_layer.update(cx, |layer, cx| {
            for id in toasts {
                layer.dismiss_toast(id, cx);
            }
        });
    }

    fn show_success(
        &mut self,
        project: &Entity<GitProject>,
        update: &GitOperationUpdate,
        summary: Message,
        cx: &mut Context<Self>,
    ) {
        // What git printed takes more than a line; one is a sentence that only
        // says the summary again.
        let output = update
            .details
            .as_ref()
            .map(|details| readable_output(&details.translated()))
            .filter(|output| output.lines().count() > 1);
        let Some(output) = output else {
            self.show_toast(summary.translated(), ToastKind::Success, cx);
            return;
        };
        let output = OperationOutput {
            operation: update.kind.name(),
            output: output.into(),
        };
        let workspace = cx.weak_entity();
        let project = project.downgrade();
        self.show_toast_with_action(
            summary.translated(),
            ToastKind::Success,
            t!("workspace.operation.details"),
            move |_, _, cx| {
                let Some(project) = project.upgrade() else {
                    return;
                };
                workspace
                    .update(cx, |this, cx| {
                        this.show_project(&project, cx);
                        if let Some(operations) = this.operations_of(&project) {
                            operations.last_operation_output = Some(output.clone());
                        }
                        cx.notify();
                    })
                    .ok();
            },
            cx,
        );
    }

    fn show_failure(
        &mut self,
        project: &Entity<GitProject>,
        update: &GitOperationUpdate,
        summary: Message,
        cx: &mut Context<Self>,
    ) {
        let worktree = self.failed_operation_worktree(project, update, cx);
        let in_view = self.shows_project(project) && self.effective_worktree_path(cx) == worktree;
        let surface = failure_surface(update, in_view);
        let stopped = stopped_on_conflict(update);
        if stopped {
            self.set_status_message(summary.clone(), cx);
        } else {
            self.set_status_error(summary.clone(), cx);
        }

        let mid_operation = stopped || !project.read(cx).repo_state_at(&worktree).is_clean();
        if let Some(operations) = self.operations_of(project) {
            if surface != FailureSurface::InProgressBanner && has_banner(update) {
                operations.failed_mid_operation = mid_operation;
            }
        }
        if surface != FailureSurface::Toast {
            return;
        }

        let kind = if stopped {
            ToastKind::Warning
        } else {
            ToastKind::Error
        };
        let toast = if stopped || has_banner(update) {
            // The rest is said where it can be acted on.
            let workspace = cx.weak_entity();
            let project = project.downgrade();
            self.show_toast_with_action(
                summary.translated(),
                kind,
                t!("workspace.operation.show"),
                move |_, _, cx| {
                    let Some(project) = project.upgrade() else {
                        return;
                    };
                    workspace
                        .update(cx, |this, cx| this.show_project(&project, cx))
                        .ok();
                },
                cx,
            )
        } else {
            let text = match &update.details {
                Some(details) => t!(
                    "workspace.operation.failure",
                    summary = summary.translated(),
                    details = readable_output(&details.translated())
                ),
                None => summary.translated(),
            };
            self.toast_layer
                .update(cx, |layer, cx| layer.show_toast(text, kind, cx))
        };
        if let Some(operations) = self.operations_of(project) {
            operations.failure_toasts.push(FailureToast {
                id: toast,
                kind: update.kind,
                mid_operation,
                banner_waiting: stopped || has_banner(update),
            });
        }
    }

    /// Bring the tab of `project` to the front, if it is still open.
    fn show_project(&mut self, project: &Entity<GitProject>, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|tab| &tab.project == project) else {
            return;
        };
        self.home_visible = false;
        if index == self.active_tab {
            self.dismiss_covered_toasts(cx);
            cx.notify();
        } else {
            self.set_active_tab(index, cx);
        }
    }

    /// The tab in front is on screen, and so are the banners its toasts stood
    /// in for.
    pub(super) fn dismiss_covered_toasts(&mut self, cx: &mut Context<Self>) {
        if let Some(operations) = self.active_operations_mut() {
            let covered = operations.retire_toasts(|toast| toast.banner_waiting);
            self.dismiss_toasts(covered, cx);
        }
    }

    /// Put away what was said about an operation `project` is no longer in the
    /// middle of: it was committed, continued or aborted, here or elsewhere.
    pub(super) fn retire_finished_failures(
        &mut self,
        project: &Entity<GitProject>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter().find(|tab| &tab.project == project) else {
            return;
        };
        let worktree = match &tab.operations.last_failed_git_operation {
            Some(update) => self.failed_operation_worktree(project, update, cx),
            None => tab.effective_repo_path(cx),
        };
        if !project.read(cx).repo_state_at(&worktree).is_clean() {
            return;
        }
        let retired = self
            .operations_of(project)
            .and_then(|operations| operations.leave_operation());
        if let Some(toasts) = retired {
            self.dismiss_toasts(toasts, cx);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(kind: GitOperationKind, failure: Option<OperationFailure>) -> GitOperationUpdate {
        GitOperationUpdate {
            id: 1,
            kind,
            state: GitOperationState::Failed,
            summary: Message::verbatim("summary"),
            details: None,
            remote_name: None,
            branch_name: None,
            retryable: false,
            worktree_path: None,
            pull: None,
            failure,
        }
    }

    #[test]
    fn a_failure_on_screen_has_one_place() {
        let push = failed(GitOperationKind::Push, Some(OperationFailure::PushRejected));
        assert_eq!(failure_surface(&push, true), FailureSurface::Banner);
        let stage = failed(GitOperationKind::Stage, None);
        assert_eq!(failure_surface(&stage, true), FailureSurface::Toast);
    }

    #[test]
    fn a_failure_out_of_sight_is_a_toast() {
        for kind in [GitOperationKind::Push, GitOperationKind::Stage] {
            assert_eq!(
                failure_surface(&failed(kind, None), false),
                FailureSurface::Toast
            );
        }
    }

    /// The banner of the operation in progress has Continue, Skip and Abort; a
    /// failure banner above it would only say the same in red.
    #[test]
    fn stopping_on_conflicts_is_not_a_failure() {
        for kind in [
            GitOperationKind::Merge,
            GitOperationKind::Rebase,
            GitOperationKind::CherryPick,
            GitOperationKind::Revert,
            GitOperationKind::Pull,
        ] {
            let stopped = failed(kind, Some(OperationFailure::StoppedOnConflict));
            assert_eq!(
                failure_surface(&stopped, true),
                FailureSurface::InProgressBanner
            );
            let mut operations = TabOperations::default();
            operations.note(&stopped);
            assert!(operations.last_failed_git_operation.is_none());
        }
    }

    #[test]
    fn a_failed_stage_does_not_take_the_place_of_a_failed_push() {
        let mut operations = TabOperations::default();
        operations.note(&failed(GitOperationKind::Push, None));
        operations.note(&failed(GitOperationKind::Stage, None));
        assert_eq!(
            operations.last_failed_git_operation.map(|op| op.kind),
            Some(GitOperationKind::Push)
        );
    }

    #[test]
    fn pulling_settles_a_push_refused_for_being_behind() {
        let pulled = GitOperationUpdate {
            state: GitOperationState::Succeeded,
            ..failed(GitOperationKind::Pull, None)
        };
        let mut operations = TabOperations::default();
        operations.note(&failed(
            GitOperationKind::Push,
            Some(OperationFailure::PushRejected),
        ));
        operations.note(&pulled);
        assert!(operations.last_failed_git_operation.is_none());

        operations.note(&failed(GitOperationKind::Push, None));
        operations.note(&pulled);
        assert!(operations.last_failed_git_operation.is_some());
    }

    #[test]
    fn leaving_the_operation_takes_what_was_said_about_it_along() {
        let toast = |id, mid_operation| FailureToast {
            id,
            kind: GitOperationKind::Stage,
            mid_operation,
            banner_waiting: false,
        };
        let mut operations = TabOperations {
            last_failed_git_operation: Some(failed(GitOperationKind::Commit, None)),
            failed_mid_operation: true,
            failure_toasts: vec![toast(1, true), toast(2, false)],
            ..Default::default()
        };
        assert_eq!(operations.leave_operation(), Some(vec![1]));
        assert!(operations.last_failed_git_operation.is_none());
        assert_eq!(operations.failure_toasts.len(), 1);

        operations.last_failed_git_operation = Some(failed(GitOperationKind::Push, None));
        assert_eq!(operations.leave_operation(), None);
        assert!(operations.last_failed_git_operation.is_some());
    }

    /// The first thing a hook prints is what it is about to do, not why it
    /// said no.
    #[test]
    fn a_hook_that_said_no_is_named_and_its_output_kept() {
        let hook = OperationFailure::HookRejected {
            hook: "pre-commit".into(),
        };
        let text = FailureText::of(Some(&hook), "Checking formatting...\na.rs: too long");
        assert_eq!(text.reason, "The pre-commit hook stopped it.");
        assert_eq!(
            text.full.as_deref(),
            Some("Checking formatting...\na.rs: too long")
        );
    }

    #[test]
    fn the_reason_is_the_line_that_says_why() {
        let text = FailureText::of(
            None,
            "To ../origin.git\n ! [remote rejected] main -> main (denied)\nerror: failed to push some refs to '../origin.git'",
        );
        assert_eq!(text.reason, "failed to push some refs to '../origin.git'");
        assert!(text.full.is_some_and(|full| full.contains("(denied)")));

        let sentence = FailureText::of(None, "There is no saved sign-in for github.com.");
        assert_eq!(sentence.reason, "There is no saved sign-in for github.com.");
        assert_eq!(sentence.full, None);
        assert_eq!(
            FailureText::of(None, "fatal: no space left").reason,
            "no space left"
        );
    }

    #[test]
    fn output_is_shown_without_hints_progress_and_codes() {
        assert_eq!(
            readable_output(
                "Rebasing (1/2)\rRebasing (2/2)\r\nReceiving: 1%\rReceiving: 100%, done.\nhint: use git stash\nremote: hint: pull first\nerror: could not apply 1234567\n"
            ),
            "Receiving: 100%, done.\nerror: could not apply 1234567"
        );
        assert_eq!(
            readable_output("hunk did not apply; class=Patch (31); code=ApplyFail (-35)"),
            "hunk did not apply"
        );
        assert_eq!(readable_output("a; class=b"), "a; class=b");
    }
}
