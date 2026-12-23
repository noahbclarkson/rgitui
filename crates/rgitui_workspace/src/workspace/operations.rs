use gpui::prelude::*;
use gpui::{div, px, ClickEvent, Context, Entity, SharedString};
use rgitui_git::{
    CheckoutTarget, GitOperationKind, GitOperationUpdate, GitProject, OperationFailure,
    PullAttempt, PullDiverged, PullLocalChanges, PullOptions,
};
use rgitui_i18n::{t, tp};
use rgitui_theme::{rems_from_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{scrollable, ButtonSize, Icon, IconButton, IconName, IconSize, Label, LabelSize};

use crate::{ConfirmAction, ToastKind};

use super::state::TabOperations;
use super::Workspace;

impl Workspace {
    /// The operations of the tab showing `project`, while it is open.
    pub(super) fn operations_of(
        &mut self,
        project: &Entity<GitProject>,
    ) -> Option<&mut TabOperations> {
        self.tabs
            .iter_mut()
            .find(|tab| &tab.project == project)
            .map(|tab| &mut tab.operations)
    }

    /// The operations of the tab in front.
    pub(super) fn active_operations_mut(&mut self) -> Option<&mut TabOperations> {
        self.tabs
            .get_mut(self.active_tab)
            .map(|tab| &mut tab.operations)
    }

    /// What git printed for the operation that just succeeded, opened from its
    /// toast.
    pub(super) fn render_operation_output_bar(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let output = self
            .tabs
            .get(self.active_tab)?
            .operations
            .last_operation_output
            .as_ref()?;
        let header = div()
            .h_flex()
            .w_full()
            .min_h(rems_from_px(28.))
            .px(px(10.))
            .py(px(2.))
            .gap(px(6.))
            .child(
                Icon::new(IconName::Check)
                    .size(IconSize::XSmall)
                    .color(Color::Success),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(output.operation.translated())
                        .size(LabelSize::XSmall)
                        .weight(gpui::FontWeight::SEMIBOLD)
                        .truncate(),
                ),
            )
            .child(
                IconButton::new("output-dismiss", IconName::X)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip(t!("common.dismiss"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(operations) = this.active_operations_mut() {
                            operations.last_operation_output = None;
                        }
                        cx.notify();
                    })),
            );
        Some(
            div()
                .id("operation-output-bar")
                .v_flex()
                .w_full()
                .map(|el| {
                    super::layout::banner_ground(
                        el,
                        cx.status().success,
                        cx.status().success_background,
                        cx,
                    )
                })
                .child(header)
                .child(render_git_output(
                    "operation-output",
                    output.output.clone(),
                    cx,
                ))
                .into_any_element(),
        )
    }

    /// How Pull runs, as chosen in Settings.
    pub(super) fn pull_options_setting(cx: &gpui::App) -> PullOptions {
        cx.try_global::<rgitui_settings::SettingsState>()
            .map(|state| PullOptions {
                local_changes: state.settings().pull_local_changes,
                diverged: state.settings().pull_diverged,
            })
            .unwrap_or_default()
    }

    /// Stashes the changes that stopped a checkout in `project`, then checks
    /// `target` out where the failed one ran.
    pub(super) fn stash_and_checkout(
        &mut self,
        project: &Entity<GitProject>,
        update: &GitOperationUpdate,
        target: CheckoutTarget,
        cx: &mut Context<Self>,
    ) {
        let worktree_path = self.failed_operation_worktree(project, update, cx);
        self.dismiss_failed_operation(project);
        project.update(cx, |proj, cx| {
            proj.checkout_at(target, true, &worktree_path, cx).detach();
        });
    }

    /// Ask before running `action` in every open repository, naming each with
    /// the branch it has out: some may not have been looked at in a while.
    pub(super) fn confirm_for_all_tabs(
        &mut self,
        action: fn(Vec<String>) -> ConfirmAction,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.is_empty() {
            return;
        }
        let repositories = self
            .tabs
            .iter()
            .map(|tab| {
                let path = tab.effective_repo_path(cx);
                match tab.project.read(cx).head_branch_at(&path) {
                    Some(branch) => format!("{} ({branch})", tab.name),
                    None => tab.name.clone(),
                }
            })
            .collect();
        self.dialogs.confirm_dialog.update(cx, |dialog, cx| {
            dialog.show_visible(action(repositories), cx);
        });
    }

    pub(super) fn push_all(&mut self, cx: &mut Context<Self>) {
        self.show_toast(
            tp!("workspace.push_all.started", self.tabs.len()),
            ToastKind::Info,
            cx,
        );
        for tab in &self.tabs {
            let worktree_path = tab.effective_repo_path(cx);
            tab.project.update(cx, |proj, cx| {
                proj.push_default_at(false, &worktree_path, cx).detach();
            });
        }
    }

    pub(super) fn pull_all(&mut self, cx: &mut Context<Self>) {
        self.show_toast(
            tp!("workspace.pull_all.started", self.tabs.len()),
            ToastKind::Info,
            cx,
        );
        let options = Self::pull_options_setting(cx);
        for tab in &self.tabs {
            let worktree_path = tab.effective_repo_path(cx);
            tab.project.update(cx, |proj, cx| {
                proj.pull_default_at(options, &worktree_path, cx).detach();
            });
        }
    }

    /// The checkout a failed operation of `project` ran in, carried on the
    /// update itself. Resolving it from what is being inspected *now* is wrong
    /// whenever the failure arrives after the user has moved on — and for a
    /// network operation, whose failure is a timeout or a rejected push,
    /// arriving late is the normal case. Falling back to the tab's checkout
    /// covers operations that record no worktree.
    pub(super) fn failed_operation_worktree(
        &self,
        project: &Entity<GitProject>,
        update: &GitOperationUpdate,
        cx: &gpui::App,
    ) -> std::path::PathBuf {
        update
            .worktree_path
            .clone()
            .or_else(|| {
                self.tabs
                    .iter()
                    .find(|tab| &tab.project == project)
                    .map(|tab| tab.effective_repo_path(cx))
            })
            .unwrap_or_else(|| project.read(cx).repo_path().to_path_buf())
    }

    /// Get past the failure in `update`, which happened in `project`, the way
    /// its banner offered.
    pub(super) fn recover_git_operation(
        &mut self,
        project: &Entity<GitProject>,
        update: &GitOperationUpdate,
        recovery: Recovery,
        cx: &mut Context<Self>,
    ) {
        let worktree_path = self.failed_operation_worktree(project, update, cx);
        let options = recovery.pull_options(retry_pull_options(
            update.pull,
            Self::pull_options_setting(cx),
        ));
        project.update(cx, |proj, cx| {
            // The branch the failure was about, which is not always the one a
            // plain pull would take.
            match (&update.remote_name, &update.branch_name) {
                (Some(remote), Some(branch)) => {
                    proj.pull_from_at(remote, branch, options, &worktree_path, cx)
                }
                _ => proj.pull_default_at(options, &worktree_path, cx),
            }
            .detach();
        });
        self.dismiss_failed_operation(project);
    }

    pub(super) fn dismiss_failed_operation(&mut self, project: &Entity<GitProject>) {
        if let Some(operations) = self.operations_of(project) {
            operations.clear_failure();
        }
    }

    /// Run the failed operation in `update` again, in `project`, where it ran.
    pub(super) fn retry_git_operation(
        &mut self,
        project: &Entity<GitProject>,
        update: &GitOperationUpdate,
        cx: &mut Context<Self>,
    ) {
        if update.kind == GitOperationKind::Pull {
            return self.recover_git_operation(project, update, Recovery::Pull, cx);
        }
        let worktree_path = self.failed_operation_worktree(project, update, cx);

        let handled = project.update(cx, |proj, cx| match update.kind {
            GitOperationKind::Fetch => {
                if let Some(remote_name) = update.remote_name.as_deref() {
                    proj.fetch_at(remote_name, &worktree_path, cx).detach();
                    true
                } else {
                    proj.fetch_default_at(&worktree_path, cx).detach();
                    true
                }
            }
            GitOperationKind::Push | GitOperationKind::ForcePush => {
                let force = update.kind == GitOperationKind::ForcePush;
                if let Some(remote_name) = update.remote_name.as_deref() {
                    proj.push_at(remote_name, force, &worktree_path, cx)
                        .detach();
                    true
                } else {
                    proj.push_default_at(force, &worktree_path, cx).detach();
                    true
                }
            }
            GitOperationKind::Checkout => {
                if let Some(target) = blocked_checkout(update) {
                    proj.checkout_at(target.clone(), false, &worktree_path, cx)
                        .detach();
                    true
                } else if let Some(branch_name) = update.branch_name.as_deref() {
                    proj.checkout_branch_at(branch_name, &worktree_path, cx)
                        .detach();
                    true
                } else {
                    false
                }
            }
            GitOperationKind::Merge => {
                if let Some(branch_name) = update.branch_name.as_deref() {
                    proj.merge_branch_at(branch_name, &worktree_path, cx)
                        .detach();
                    true
                } else {
                    false
                }
            }
            GitOperationKind::RemoveRemote => {
                if let Some(remote_name) = update.remote_name.as_deref() {
                    proj.remove_remote(remote_name, cx).detach();
                    true
                } else {
                    false
                }
            }
            _ => false,
        });

        if !handled {
            self.show_toast(t!("workspace.operation.not_retryable"), ToastKind::Info, cx);
        } else {
            self.dismiss_failed_operation(project);
        }
    }
}

/// Git's own output in a banner: a few lines, and the rest by scrolling.
pub(super) fn render_git_output(
    id: &'static str,
    output: SharedString,
    cx: &gpui::App,
) -> impl IntoElement {
    scrollable(
        id,
        div()
            .id((id, 0usize))
            .w_full()
            .max_h(rems_from_px(160.))
            // Under the text of the row above, past its icon.
            .pl(px(30.))
            .pr(px(10.))
            .pb(px(6.))
            .child(
                div()
                    .code_text(cx)
                    .text_color(cx.colors().text_muted)
                    .child(output),
            ),
    )
}

/// What a checkout stopped by uncommitted changes was checking out.
fn blocked_checkout(update: &GitOperationUpdate) -> Option<&CheckoutTarget> {
    match &update.failure {
        Some(OperationFailure::LocalChangesInTheWay { checkout, .. }) => checkout.as_ref(),
        _ => None,
    }
}

/// A pull that gets past a failure where repeating what failed would not. Its
/// banner offers it as a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Recovery {
    Pull,
    PullAutostash,
    PullMerge,
    PullRebase,
}

impl Recovery {
    pub(super) fn label(self) -> SharedString {
        match self {
            Recovery::Pull => t!("toolbar.pull"),
            Recovery::PullAutostash => t!("common.pull_autostash"),
            Recovery::PullMerge => t!("workspace.diverged.merge"),
            Recovery::PullRebase => t!("workspace.diverged.rebase"),
        }
    }

    pub(super) fn tooltip(self) -> Option<SharedString> {
        match self {
            Recovery::Pull | Recovery::PullAutostash => None,
            Recovery::PullMerge => Some(t!("workspace.diverged.merge.tooltip")),
            Recovery::PullRebase => Some(t!("workspace.diverged.rebase.tooltip")),
        }
    }

    /// `options` with this button's choice in place of the one they hold.
    fn pull_options(self, options: PullOptions) -> PullOptions {
        match self {
            Recovery::Pull => options,
            Recovery::PullAutostash => PullOptions {
                local_changes: PullLocalChanges::Autostash,
                ..options
            },
            Recovery::PullMerge => PullOptions {
                diverged: PullDiverged::Merge,
                ..options
            },
            Recovery::PullRebase => PullOptions {
                diverged: PullDiverged::Rebase,
                ..options
            },
        }
    }
}

/// What the banner for a failed operation offers besides Retry, the button to
/// lead with first.
pub(super) fn recoveries(update: &GitOperationUpdate) -> &'static [Recovery] {
    match update.failure {
        Some(OperationFailure::PullDiverged) => &[Recovery::PullMerge, Recovery::PullRebase],
        Some(OperationFailure::PushRejected) => &[Recovery::Pull],
        _ if update
            .pull
            .is_some_and(|pull| pull.blocked_by_local_changes) =>
        {
            &[Recovery::PullAutostash]
        }
        _ => &[],
    }
}

/// How a retried pull should run.
///
/// What the pull was explicitly run with is kept: the user may have asked for
/// autostash or a rebase against the setting, and a pull lost to a timeout
/// should not come back as a plain one that is then blocked. Anything else
/// follows the setting as it stands now, so changing it and pressing Retry
/// does what was just chosen.
fn retry_pull_options(attempt: Option<PullAttempt>, setting: PullOptions) -> PullOptions {
    let ran_with = attempt.map(|attempt| attempt.options).unwrap_or_default();
    PullOptions {
        local_changes: match ran_with.local_changes {
            PullLocalChanges::Autostash => PullLocalChanges::Autostash,
            _ => setting.local_changes,
        },
        diverged: match ran_with.diverged {
            PullDiverged::GitConfig => setting.diverged,
            chosen => chosen,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_git::GitOperationState;
    use rgitui_i18n::Message;

    fn options(local_changes: PullLocalChanges, diverged: PullDiverged) -> PullOptions {
        PullOptions {
            local_changes,
            diverged,
        }
    }

    fn attempt(options: PullOptions) -> Option<PullAttempt> {
        Some(PullAttempt {
            options,
            blocked_by_local_changes: false,
        })
    }

    fn update(id: u64, kind: GitOperationKind, state: GitOperationState) -> GitOperationUpdate {
        GitOperationUpdate {
            id,
            kind,
            state,
            summary: Message::verbatim("summary"),
            details: None,
            remote_name: None,
            branch_name: None,
            retryable: false,
            worktree_path: None,
            pull: None,
            failure: None,
        }
    }

    #[test]
    fn a_pull_is_retried_with_what_it_was_explicitly_run_with() {
        let ran_with = options(PullLocalChanges::Autostash, PullDiverged::Rebase);
        assert_eq!(
            retry_pull_options(
                attempt(ran_with),
                options(PullLocalChanges::RequireClean, PullDiverged::Merge)
            ),
            ran_with,
            "an explicit autostash pull must not be retried as the setting's plain one"
        );
    }

    #[test]
    fn any_other_pull_is_retried_with_the_setting_as_it_stands() {
        for ran_with in [
            None,
            attempt(PullOptions::default()),
            attempt(options(
                PullLocalChanges::RequireClean,
                PullDiverged::GitConfig,
            )),
        ] {
            for setting in [
                options(PullLocalChanges::GitDecides, PullDiverged::Merge),
                options(PullLocalChanges::Autostash, PullDiverged::GitConfig),
                options(PullLocalChanges::RequireClean, PullDiverged::Rebase),
            ] {
                assert_eq!(retry_pull_options(ran_with, setting), setting);
            }
        }
    }

    #[test]
    fn each_recovery_changes_only_what_it_is_about() {
        let stopped = options(PullLocalChanges::Autostash, PullDiverged::GitConfig);
        assert_eq!(Recovery::Pull.pull_options(stopped), stopped);
        assert_eq!(
            Recovery::PullMerge.pull_options(stopped),
            options(PullLocalChanges::Autostash, PullDiverged::Merge)
        );
        assert_eq!(
            Recovery::PullRebase.pull_options(stopped),
            options(PullLocalChanges::Autostash, PullDiverged::Rebase)
        );
        assert_eq!(
            Recovery::PullAutostash
                .pull_options(options(PullLocalChanges::RequireClean, PullDiverged::Merge)),
            options(PullLocalChanges::Autostash, PullDiverged::Merge)
        );
    }

    #[test]
    fn the_banner_offers_what_gets_past_each_failure() {
        let mut failed = update(1, GitOperationKind::Pull, GitOperationState::Failed);
        assert_eq!(recoveries(&failed), &[]);
        failed.failure = Some(OperationFailure::PullDiverged);
        assert_eq!(
            recoveries(&failed),
            &[Recovery::PullMerge, Recovery::PullRebase]
        );
        failed.failure = Some(OperationFailure::PushRejected);
        assert_eq!(recoveries(&failed), &[Recovery::Pull]);
        failed.failure = None;
        failed.pull = Some(PullAttempt {
            options: PullOptions::default(),
            blocked_by_local_changes: true,
        });
        assert_eq!(recoveries(&failed), &[Recovery::PullAutostash]);
    }

    /// Two repositories number their operations independently, so the end of
    /// one's must not touch the other's.
    #[test]
    fn a_tabs_operations_are_its_own() {
        let (mut one, mut two) = (TabOperations::default(), TabOperations::default());
        one.note(&update(
            7,
            GitOperationKind::Push,
            GitOperationState::Running,
        ));
        two.note(&update(
            7,
            GitOperationKind::Push,
            GitOperationState::Running,
        ));

        one.note(&update(
            7,
            GitOperationKind::Push,
            GitOperationState::Failed,
        ));
        assert!(one.active_operations.is_empty() && one.active_git_operation.is_none());
        assert!(one.last_failed_git_operation.is_some());
        assert_eq!(two.active_operations.len(), 1);
        assert!(two.last_failed_git_operation.is_none());

        two.note(&update(
            7,
            GitOperationKind::Push,
            GitOperationState::Succeeded,
        ));
        assert!(one.last_failed_git_operation.is_some());
        one.note(&update(
            8,
            GitOperationKind::Push,
            GitOperationState::Succeeded,
        ));
        assert!(one.last_failed_git_operation.is_none());
    }
}
