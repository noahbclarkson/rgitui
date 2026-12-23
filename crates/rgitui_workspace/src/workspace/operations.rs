use std::time::Instant;

use gpui::prelude::*;
use gpui::{div, px, ClickEvent, Context, SharedString};
use rgitui_git::{
    CheckoutTarget, GitOperationKind, GitOperationUpdate, OperationFailure, PullAttempt,
    PullLocalChanges,
};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    scrollable, ButtonSize, ButtonStyle, Icon, IconButton, IconName, IconSize, Label, LabelSize,
};

use crate::ToastKind;

use super::{Workspace, OPERATION_OUTPUT_AUTO_HIDE_SECS};

impl Workspace {
    pub(super) fn schedule_operation_output_auto_hide(
        &mut self,
        timestamp: Instant,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(
                    OPERATION_OUTPUT_AUTO_HIDE_SECS,
                ))
                .await;
            cx.update(|cx| {
                this.update(cx, |this, cx| {
                    if let Some(output) = &this.operations.last_operation_output {
                        if output.timestamp == timestamp && !output.expanded && !output.is_error {
                            this.operations.last_operation_output = None;
                            cx.notify();
                        }
                    }
                })
                .ok();
            })
        })
        .detach();
    }

    pub(super) fn render_operation_output_bar(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let output = self.operations.last_operation_output.as_ref()?;
        let colors = cx.colors().clone();

        let accent = if output.is_error {
            cx.status().error
        } else {
            cx.status().success
        };
        let bg = if output.is_error {
            cx.status().error_background
        } else {
            cx.status().success_background
        };
        let icon = if output.is_error {
            IconName::FileConflict
        } else {
            IconName::Check
        };
        let icon_color = if output.is_error {
            Color::Error
        } else {
            Color::Success
        };

        let operation_label = output.operation.translated();
        let full_output = output.output.translated();
        let first_line: SharedString = full_output.lines().next().unwrap_or("").to_string().into();
        let expanded = output.expanded;
        let has_multiple_lines = full_output.lines().count() > 1;

        let mut bar = div()
            .id("operation-output-bar")
            .v_flex()
            .w_full()
            .bg(bg)
            .border_b_1()
            .border_color(accent);

        let mut header = div()
            .h_flex()
            .w_full()
            .min_h(px(28.))
            .px(px(10.))
            .py(px(2.))
            .gap(px(6.))
            .items_center()
            .child(Icon::new(icon).size(IconSize::XSmall).color(icon_color))
            .child(
                Label::new(operation_label)
                    .size(LabelSize::XSmall)
                    .weight(gpui::FontWeight::SEMIBOLD),
            )
            .child(
                div().flex_1().min_w_0().overflow_hidden().child(
                    Label::new(first_line)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                ),
            );

        if has_multiple_lines {
            header = header.child(
                IconButton::new(
                    "output-expand",
                    if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                )
                .size(ButtonSize::Compact)
                .style(ButtonStyle::Transparent)
                .color(Color::Muted)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(op_output) = &mut this.operations.last_operation_output {
                        op_output.expanded = !op_output.expanded;
                    }
                    cx.notify();
                })),
            );
        }

        header = header.child(
            IconButton::new("output-dismiss", IconName::X)
                .size(ButtonSize::Compact)
                .style(ButtonStyle::Transparent)
                .color(Color::Muted)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.operations.last_operation_output = None;
                    cx.notify();
                })),
        );

        bar = bar.child(header);

        if expanded {
            bar = bar.child(scrollable(
                "operation-output-scroll",
                div()
                    .id("operation-output-content")
                    .w_full()
                    .max_h(px(120.))
                    .px(px(10.))
                    .pb(px(6.))
                    .child(
                        div()
                            .code_text(cx)
                            .text_color(colors.text_muted)
                            .whitespace_nowrap()
                            .child(full_output),
                    ),
            ));
        }

        Some(bar.into_any_element())
    }

    /// What Pull does about uncommitted changes, as chosen in Settings.
    pub(super) fn pull_local_changes_setting(cx: &gpui::App) -> PullLocalChanges {
        cx.try_global::<rgitui_settings::SettingsState>()
            .map(|state| state.settings().pull_local_changes)
            .unwrap_or_default()
    }

    /// Takes a failed operation's banner and output away.
    pub(super) fn dismiss_failure(&mut self) {
        self.operations.last_failed_git_operation = None;
        self.operations
            .last_operation_output
            .take_if(|output| output.is_error);
    }

    /// Stashes the changes that stopped a checkout, then checks `target` out
    /// where the failed one ran.
    pub(super) fn stash_and_checkout(
        &mut self,
        update: &GitOperationUpdate,
        target: CheckoutTarget,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.active_project().cloned() else {
            return;
        };
        let worktree_path = update
            .worktree_path
            .clone()
            .unwrap_or_else(|| self.effective_worktree_path(cx));
        self.dismiss_failure();
        project.update(cx, |proj, cx| {
            proj.checkout_at(target, true, &worktree_path, cx).detach();
        });
    }

    /// Run a failed operation again. `with_autostash` repeats a pull with
    /// autostash whatever it was first run with — the banner offers that when
    /// uncommitted changes are what stopped it.
    pub(super) fn retry_git_operation(
        &mut self,
        update: &GitOperationUpdate,
        with_autostash: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.active_project().cloned() else {
            self.show_toast("No active repository to retry.", ToastKind::Warning, cx);
            return;
        };

        // The checkout the operation actually ran in, carried on the update
        // itself. Resolving it here from what is being inspected *now* is
        // wrong whenever the failure arrives after the user has moved on —
        // and for a network operation, whose failure is a timeout or a
        // rejected push, arriving late is the normal case. Falling back to the
        // effective path covers operations that record no worktree.
        let worktree_path = update
            .worktree_path
            .clone()
            .unwrap_or_else(|| self.effective_worktree_path(cx));

        let local_changes = retry_pull_local_changes(
            update.pull,
            Self::pull_local_changes_setting(cx),
            with_autostash,
        );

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
            GitOperationKind::Pull => {
                if let Some(remote_name) = update.remote_name.as_deref() {
                    proj.pull_at(remote_name, local_changes, &worktree_path, cx)
                        .detach();
                    true
                } else {
                    proj.pull_default_at(local_changes, &worktree_path, cx)
                        .detach();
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
            self.show_toast(
                "This operation cannot be retried automatically.",
                ToastKind::Info,
                cx,
            );
        } else {
            self.operations.last_failed_git_operation = None;
        }
    }
}

/// What a checkout stopped by uncommitted changes was checking out.
fn blocked_checkout(update: &GitOperationUpdate) -> Option<&CheckoutTarget> {
    match &update.failure {
        Some(OperationFailure::LocalChangesInTheWay { checkout, .. }) => checkout.as_ref(),
        _ => None,
    }
}

/// How a retried pull should treat uncommitted changes.
///
/// A pull that ran with autostash is retried with it: the user may have asked
/// for it explicitly, against the setting, and a pull lost to a timeout should
/// not come back as a plain one that their changes then block. Anything else
/// follows the setting as it stands now, so changing it and pressing Retry
/// does what was just chosen.
fn retry_pull_local_changes(
    attempt: Option<PullAttempt>,
    setting: PullLocalChanges,
    with_autostash: bool,
) -> PullLocalChanges {
    let ran_with_autostash =
        attempt.is_some_and(|attempt| attempt.local_changes == PullLocalChanges::Autostash);
    if with_autostash || ran_with_autostash {
        PullLocalChanges::Autostash
    } else {
        setting
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(local_changes: PullLocalChanges) -> Option<PullAttempt> {
        Some(PullAttempt {
            local_changes,
            blocked_by_local_changes: false,
        })
    }

    #[test]
    fn a_pull_that_ran_with_autostash_is_retried_with_it() {
        assert_eq!(
            retry_pull_local_changes(
                attempt(PullLocalChanges::Autostash),
                PullLocalChanges::RequireClean,
                false
            ),
            PullLocalChanges::Autostash,
            "an explicit autostash pull must not be retried as the setting's plain one"
        );
    }

    #[test]
    fn any_other_pull_is_retried_with_the_setting_as_it_stands() {
        for ran_with in [
            None,
            attempt(PullLocalChanges::GitDecides),
            attempt(PullLocalChanges::RequireClean),
        ] {
            for setting in [
                PullLocalChanges::GitDecides,
                PullLocalChanges::Autostash,
                PullLocalChanges::RequireClean,
            ] {
                assert_eq!(retry_pull_local_changes(ran_with, setting, false), setting);
            }
        }
    }

    #[test]
    fn retrying_with_autostash_overrides_the_setting() {
        assert_eq!(
            retry_pull_local_changes(
                attempt(PullLocalChanges::RequireClean),
                PullLocalChanges::RequireClean,
                true
            ),
            PullLocalChanges::Autostash
        );
    }
}
