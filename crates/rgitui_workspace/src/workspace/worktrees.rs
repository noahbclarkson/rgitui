//! Keeping track of worktrees: reviewing one against the trunk, the
//! "changed since you last looked" marks, the worktrees overview, and the
//! worktree lifecycle actions offered from the sidebar and the overview.

use std::path::{Path, PathBuf};

use gpui::{Context, Entity, SharedString};
use rgitui_diff::DiffSource;
use rgitui_git::{CommitInfo, GitProject, ReviewSummary, Signature};
use rgitui_i18n::{msg, t, tp, Message};

use crate::worktrees_panel::{overview_rows, WorktreesPanelEvent};
use crate::{ConfirmAction, SidebarEvent, ToastKind};

use super::{BottomPanelMode, InspectingWorktree, RightPanelMode, Workspace};

/// The sentence above a review's files: what is compared with what, over how
/// many commits, and whether uncommitted changes are part of it.
pub(super) fn review_title(subject: &str, summary: &ReviewSummary) -> SharedString {
    if summary.includes_uncommitted {
        tp!(
            "review.title_uncommitted",
            summary.commits,
            subject = subject,
            base = summary.base
        )
    } else {
        tp!(
            "review.title",
            summary.commits,
            subject = subject,
            base = summary.base
        )
    }
}

/// Where a review's content came from, which decides what can be done with
/// it. Committed work is the difference between two commits, and its hunks
/// can be applied and reverted. Work that runs on to `checkout`'s working
/// tree ends at files no commit holds, so the source has to name them: a
/// commit pair would describe other content than the rows on screen.
pub(super) fn review_source(summary: &ReviewSummary, checkout: PathBuf) -> DiffSource {
    if summary.includes_uncommitted {
        DiffSource::Checkout {
            base: summary.merge_base.to_string(),
            checkout,
        }
    } else {
        DiffSource::Compare {
            from: summary.merge_base.to_string(),
            to: summary.head.to_string(),
        }
    }
}

/// A review as the UI thread asks for it.
struct ReviewRequest {
    /// The checkout or repository the refs are resolved in, and whose working
    /// tree is included.
    checkout: PathBuf,
    base: String,
    head: String,
    include_uncommitted: bool,
    /// What the review is of, as its title names it.
    subject: String,
    /// The worktree reviewed, which counts as looked at.
    worktree: Option<PathBuf>,
}

impl Workspace {
    /// Shows what `head` changed since it forked from `base`, two ref names
    /// in the active repository, in the detail panel: the diff of
    /// `merge-base(base, head)..head`.
    pub fn review_refs(&mut self, base: &str, head: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let checkout = tab.project.read(cx).repo_path().to_path_buf();
        self.run_review(
            ReviewRequest {
                checkout,
                base: base.to_string(),
                head: head.to_string(),
                include_uncommitted: false,
                subject: head.to_string(),
                worktree: None,
            },
            cx,
        );
    }

    /// Reviews the worktree at `path` against the trunk, its uncommitted
    /// changes included.
    pub(super) fn review_worktree_at(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let project = tab.project.read(cx);
        let Some(name) = project
            .worktree_at(path)
            .map(|worktree| worktree.name.clone())
        else {
            return;
        };
        let Some(trunk) = project.trunk_branch().map(|branch| branch.name.clone()) else {
            self.show_toast(t!("review.no_trunk"), ToastKind::Info, cx);
            return;
        };
        self.run_review(
            ReviewRequest {
                checkout: path.to_path_buf(),
                base: trunk,
                head: "HEAD".to_string(),
                include_uncommitted: true,
                subject: name,
                worktree: Some(path.to_path_buf()),
            },
            cx,
        );
    }

    /// Reviews branch `name` against the trunk.
    pub(super) fn review_branch(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let Some(trunk) = tab
            .project
            .read(cx)
            .trunk_branch()
            .map(|branch| branch.name.clone())
        else {
            self.show_toast(t!("review.no_trunk"), ToastKind::Info, cx);
            return;
        };
        self.review_refs(&trunk, name, cx);
    }

    /// Reviews the checkout in view against the trunk: the inspected
    /// worktree, or the repository's own checkout.
    pub(super) fn review_checkout_in_view(&mut self, cx: &mut Context<Self>) {
        let path = self.effective_worktree_path(cx);
        self.review_worktree_at(&path, cx);
    }

    fn run_review(&mut self, request: ReviewRequest, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        tab.right_panel_mode = RightPanelMode::Details;
        tab.bottom_panel_mode = BottomPanelMode::Diff;
        let detail_panel = tab.detail_panel.clone();
        let diff_viewer = tab.diff_viewer.clone();
        if let Some(path) = &request.worktree {
            self.mark_worktree_seen(path, cx);
        }
        let options = diff_viewer.read(cx).content_options();
        let request_generation = diff_viewer.update(cx, |viewer, cx| viewer.begin_diff_request(cx));
        let ReviewRequest {
            checkout,
            base,
            head,
            include_uncommitted,
            subject,
            ..
        } = request;
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let (base_for_job, head_for_job) = (base.clone(), head.clone());
            let checkout_for_job = checkout.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    rgitui_git::compute_review_diff(
                        &checkout_for_job,
                        &base_for_job,
                        &head_for_job,
                        include_uncommitted,
                        options,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                let review = match result {
                    Ok(review) => review,
                    Err(error) => {
                        this.show_toast(
                            format!(
                                "{} {}",
                                t!("review.failed", head = head, base = base),
                                rgitui_git::error_text(&error)
                            ),
                            ToastKind::Error,
                            cx,
                        );
                        return;
                    }
                };
                if diff_viewer.read(cx).generation() != request_generation {
                    return;
                }
                let source = review_source(&review.summary, checkout);
                match review.diff.files.first() {
                    Some(first) => {
                        let path = first.path.display().to_string();
                        let (first, source) = (first.clone(), source.clone());
                        diff_viewer
                            .update(cx, |viewer, cx| viewer.set_diff(first, path, source, cx));
                    }
                    None => diff_viewer.update(cx, |viewer, cx| viewer.clear(cx)),
                }
                let title = review_title(&subject, &review.summary).to_string();
                let label = Signature {
                    name: t!("review.author").to_string(),
                    email: String::new(),
                };
                let header = CommitInfo {
                    oid: review.summary.head,
                    short_id: review.summary.head.to_string()[..7].to_string(),
                    summary: title.clone(),
                    message: title,
                    author: label.clone(),
                    committer: label,
                    co_authors: Vec::new(),
                    time: chrono::Utc::now(),
                    parent_oids: vec![review.summary.merge_base],
                    refs: Vec::new(),
                    is_signed: false,
                };
                detail_panel.update(cx, |panel, cx| {
                    panel.set_review(header, review.diff, source, cx)
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Remembers the worktree at `path` as looked at, clearing its mark.
    pub(super) fn mark_worktree_seen(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        let project = tab.project.clone();
        if let Some(worktree) = project.read(cx).worktree_at(path) {
            tab.seen_worktrees.mark_seen(worktree);
        }
        self.refresh_worktree_views(&project, cx);
    }

    /// Brings the unseen marks, the sidebar's worktree rows and the overview
    /// up to date with `project`'s latest refresh. Runs for a tab in the
    /// background as well, so its tab can show that a worktree moved on.
    pub(super) fn refresh_worktree_views(
        &mut self,
        project: &Entity<GitProject>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter_mut().find(|tab| &tab.project == project) else {
            return;
        };
        let project = project.read(cx);
        // The worktree being inspected is in front of the user: whatever it
        // does, they are looking at it.
        if let Some(inspected) = tab
            .inspecting_worktree
            .as_ref()
            .and_then(|inspecting| project.worktree_at(&inspecting.path))
        {
            tab.seen_worktrees.mark_seen(inspected);
        }
        let unseen = tab.seen_worktrees.update(project.worktrees());
        let rows = overview_rows(
            project.worktrees(),
            |worktree| project.worktree_divergence(worktree),
            project.recent_commits(),
            &unseen,
        );
        let trunk = project
            .trunk_branch()
            .map(|branch| SharedString::from(branch.name.clone()));
        let marks_changed = tab.unseen_worktrees != unseen;
        tab.unseen_worktrees = unseen.clone();
        let (sidebar, panel) = (tab.sidebar.clone(), tab.worktrees_panel.clone());
        sidebar.update(cx, |sidebar, cx| sidebar.set_unseen_worktrees(unseen, cx));
        panel.update(cx, |panel, cx| panel.set_rows(rows, trunk, cx));
        if marks_changed {
            cx.notify();
        }
    }

    /// Opens or closes the worktrees overview in the bottom panel.
    pub(super) fn toggle_worktrees_overview(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        tab.bottom_panel_mode = if tab.bottom_panel_mode == BottomPanelMode::Worktrees {
            BottomPanelMode::Diff
        } else {
            BottomPanelMode::Worktrees
        };
        let project = tab.project.clone();
        self.refresh_worktree_views(&project, cx);
        cx.notify();
    }

    /// Inspects the worktree at `path`: status, staging, commit, toolbar,
    /// terminal and editor all route to it, and it counts as looked at.
    pub(super) fn inspect_worktree_at(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let Some(worktree) = tab.project.read(cx).worktree_at(path).cloned() else {
            return;
        };
        let inspecting = (!worktree.is_current).then(|| InspectingWorktree {
            name: worktree.name.clone(),
            path: worktree.path.clone(),
        });
        super::events::set_inspecting_worktree(self, inspecting, cx);
        if let (Some(oid), Some(tab)) = (worktree.head_oid, self.tabs.get(self.active_tab)) {
            tab.graph
                .update(cx, |graph, cx| graph.scroll_to_commit(oid, cx));
        }
        self.mark_worktree_seen(path, cx);
    }

    /// Goes back to the repository's own checkout, on the commit it has checked
    /// out: the graph would otherwise still point at the worktree's.
    pub(super) fn exit_inspected_worktree(&mut self, cx: &mut Context<Self>) {
        super::events::set_inspecting_worktree(self, None, cx);
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let project = tab.project.read(cx);
        let head = project
            .worktree_at(project.repo_path())
            .and_then(|worktree| worktree.head_oid);
        if let Some(oid) = head {
            tab.graph
                .update(cx, |graph, cx| graph.scroll_to_commit(oid, cx));
        }
    }

    /// Asks before `action` unless the user turned confirmations of
    /// destructive operations off, in which case it is carried out.
    pub(super) fn confirm_destructive(
        &mut self,
        action: ConfirmAction,
        warning: Option<Message>,
        cx: &mut Context<Self>,
    ) {
        let ask = cx
            .global::<rgitui_settings::SettingsState>()
            .settings()
            .confirm_destructive_operations;
        self.dialogs.confirm_dialog.update(cx, |dialog, cx| {
            if ask {
                dialog.show_with_warning(action, warning, cx);
            } else {
                dialog.confirm_without_asking(action, cx);
            }
        });
    }

    /// The path of worktree `index` of the active repository, as the sidebar
    /// lists them.
    fn worktree_path_at(&self, index: usize, cx: &gpui::App) -> Option<PathBuf> {
        let tab = self.tabs.get(self.active_tab)?;
        tab.project
            .read(cx)
            .worktrees()
            .get(index)
            .map(|worktree| worktree.path.clone())
    }

    /// Handles the sidebar's worktree lifecycle and review events. Any other
    /// event is left to the sidebar subscription.
    pub(super) fn handle_worktree_sidebar_event(
        &mut self,
        event: &SidebarEvent,
        cx: &mut Context<Self>,
    ) {
        let path_of =
            |this: &Self, index: &usize, cx: &gpui::App| this.worktree_path_at(*index, cx);
        match event {
            SidebarEvent::WorktreeReview(index) => {
                if let Some(path) = path_of(self, index, cx) {
                    self.review_worktree_at(&path, cx);
                }
            }
            SidebarEvent::WorktreeOpenTerminal(index) => {
                if let Some(path) = path_of(self, index, cx) {
                    self.open_terminal_at(&path, cx);
                }
            }
            SidebarEvent::WorktreeOpenEditor(index) => {
                if let Some(path) = path_of(self, index, cx) {
                    self.open_editor_at(&path, cx);
                }
            }
            SidebarEvent::WorktreeCreatePr(index) => {
                if let Some(path) = path_of(self, index, cx) {
                    self.create_pr_for_worktree(&path, cx);
                }
            }
            SidebarEvent::WorktreeRemoveWithBranch(index) => {
                if let Some(path) = path_of(self, index, cx) {
                    self.remove_worktree_and_branch(&path, cx);
                }
            }
            SidebarEvent::WorktreeSetLocked(index, locked) => {
                if let (Some(path), Some(tab)) =
                    (path_of(self, index, cx), self.tabs.get(self.active_tab))
                {
                    let locked = *locked;
                    tab.project.update(cx, |project, cx| {
                        project.set_worktree_locked(path, locked, cx).detach();
                    });
                }
            }
            SidebarEvent::WorktreePrune => self.prune_worktrees(cx),
            SidebarEvent::BranchReview(name) => self.review_branch(name, cx),
            _ => {}
        }
    }

    /// Handles a row action of the worktrees overview.
    pub(super) fn handle_worktrees_panel_event(
        &mut self,
        event: &WorktreesPanelEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            WorktreesPanelEvent::Inspect(path) => self.inspect_worktree_at(path, cx),
            WorktreesPanelEvent::Review(path) => self.review_worktree_at(path, cx),
            WorktreesPanelEvent::OpenTerminal(path) => self.open_terminal_at(path, cx),
            WorktreesPanelEvent::OpenEditor(path) => self.open_editor_at(path, cx),
            WorktreesPanelEvent::CreatePr(path) => self.create_pr_for_worktree(path, cx),
            WorktreesPanelEvent::Remove(path) => self.confirm_destructive(
                ConfirmAction::WorktreeRemove(path.to_string_lossy().to_string()),
                None,
                cx,
            ),
            WorktreesPanelEvent::Prune => self.prune_worktrees(cx),
        }
    }

    fn open_terminal_at(&self, path: &Path, cx: &mut Context<Self>) {
        let command = cx
            .global::<rgitui_settings::SettingsState>()
            .settings()
            .terminal_command
            .clone();
        super::layout::open_terminal(path, &command);
    }

    fn open_editor_at(&self, path: &Path, cx: &mut Context<Self>) {
        let command = cx
            .global::<rgitui_settings::SettingsState>()
            .settings()
            .editor_command
            .clone();
        super::layout::open_editor(path, &command);
    }

    /// Opens the pull request dialog for the branch the worktree at `path`
    /// has checked out, inspecting it so the dialog takes that branch.
    fn create_pr_for_worktree(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.inspect_worktree_at(path, cx);
        self.open_create_pr_dialog(cx);
    }

    /// Asks to remove the worktree at `path` and delete its branch, warning
    /// when the branch is not merged into the trunk.
    fn remove_worktree_and_branch(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let project = tab.project.read(cx);
        let Some(worktree) = project.worktree_at(path) else {
            return;
        };
        let Some(branch) = worktree.branch.clone() else {
            return;
        };
        let trunk = project.trunk_branch().map(|trunk| trunk.name.clone());
        let merged = project
            .branches()
            .iter()
            .find(|candidate| !candidate.is_remote && candidate.name == branch)
            .and_then(|candidate| candidate.is_merged_into_main);
        let warning = match (merged, trunk) {
            (Some(true), _) => None,
            (_, Some(trunk)) => Some(msg!(
                "confirm.warning.not_merged_into_trunk",
                branch = &branch,
                trunk = &trunk
            )),
            (_, None) => None,
        };
        self.confirm_destructive(
            ConfirmAction::WorktreeRemoveWithBranch {
                path: path.to_string_lossy().to_string(),
                branch,
            },
            warning,
            cx,
        );
    }

    /// Forgets the worktrees whose folders are gone.
    pub(super) fn prune_worktrees(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active_tab) {
            tab.project
                .update(cx, |project, cx| project.prune_worktrees(cx).detach());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(commits: usize, includes_uncommitted: bool) -> ReviewSummary {
        ReviewSummary {
            base: "main".into(),
            merge_base: git2::Oid::from_bytes(&[1; 20]).unwrap(),
            head: git2::Oid::from_bytes(&[2; 20]).unwrap(),
            commits,
            includes_uncommitted,
        }
    }

    #[test]
    fn a_review_title_says_what_is_compared() {
        assert_eq!(
            review_title("agent-3", &summary(4, true)),
            "agent-3 against main, 4 commits, includes uncommitted changes"
        );
        assert_eq!(
            review_title("feature", &summary(1, false)),
            "feature against main, 1 commit"
        );
    }

    /// Committed work is two commits, and can be applied and reverted. Work
    /// that includes a working tree names the checkout it was read in: the
    /// same two commits would stand for a diff that is not the one shown.
    #[test]
    fn a_review_s_source_names_the_working_tree_it_ran_on_to() {
        let checkout = PathBuf::from("/work/repo-agent");
        let committed = review_source(&summary(2, false), checkout.clone());
        assert_eq!(
            committed,
            DiffSource::Compare {
                from: "0101010101010101010101010101010101010101".into(),
                to: "0202020202020202020202020202020202020202".into(),
            }
        );
        assert!(committed.patch_source().is_some());

        let uncommitted = review_source(&summary(2, true), checkout.clone());
        assert_eq!(
            uncommitted,
            DiffSource::Checkout {
                base: "0101010101010101010101010101010101010101".into(),
                checkout: checkout.clone(),
            }
        );
        assert!(uncommitted.operations().is_empty());
        assert_eq!(uncommitted.content_checkout(), Some(checkout.as_path()));
    }
}
