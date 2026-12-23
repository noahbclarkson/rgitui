//! The bottom panel's views that list something read from the repository on
//! demand: the reflog, the bisect log and the submodules.
//!
//! Each shows the checkout in view. It is read when the view is opened and
//! again whenever a refresh may have changed it, for as long as it is up.

use std::path::PathBuf;

use gpui::{Context, Entity, SharedString};
use rgitui_git::{BisectMark, GitProject, RepoState};
use rgitui_i18n::t;

use super::{BottomPanelMode, ProjectTab, Workspace};
use crate::ToastKind;

/// What HEAD's reflog on screen was read for. A commit, checkout or reset
/// moves it, and a saved file does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReflogSource {
    worktree_path: PathBuf,
    head: Option<git2::Oid>,
    branch: Option<String>,
}

impl ReflogSource {
    fn in_view(tab: &ProjectTab, cx: &gpui::App) -> Self {
        let worktree_path = tab.effective_repo_path(cx);
        let project = tab.project.read(cx);
        Self {
            head: project
                .worktree_at(&worktree_path)
                .and_then(|worktree| worktree.head_oid),
            branch: project.head_branch_at(&worktree_path),
            worktree_path,
        }
    }

    pub fn same_checkout(&self, other: &Self) -> bool {
        self.worktree_path == other.worktree_path
    }
}

/// Why a view is being read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Load {
    /// The user asked for it: show it once it is read.
    Open,
    /// It is up, and what it shows may have changed.
    Refresh,
}

/// One reading of a listed view.
struct Reading {
    mode: BottomPanelMode,
    project: Entity<GitProject>,
    /// The checkout it is read from.
    path: PathBuf,
    load: Load,
}

impl Workspace {
    /// Show `mode` in the bottom panel of the tab in front, or go back to the
    /// diff when it is there already.
    pub(super) fn toggle_listed_view(&mut self, mode: BottomPanelMode, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        if tab.bottom_panel_mode == mode {
            tab.bottom_panel_mode = BottomPanelMode::Diff;
            cx.notify();
            return;
        }
        let project = tab.project.clone();
        self.load_listed_view(mode, &project, Load::Open, cx);
    }

    /// Read the listed view up in `project`'s tab again, if one is.
    pub(super) fn refresh_listed_view(
        &mut self,
        project: &Entity<GitProject>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.project == *project) else {
            return;
        };
        let mode = tab.bottom_panel_mode;
        if mode == BottomPanelMode::Reflog
            && tab.reflog_view.read(cx).source() == Some(&ReflogSource::in_view(tab, cx))
        {
            return;
        }
        self.load_listed_view(mode, project, Load::Refresh, cx);
    }

    fn load_listed_view(
        &mut self,
        mode: BottomPanelMode,
        project: &Entity<GitProject>,
        load: Load,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.project == *project) else {
            return;
        };
        let path = tab.effective_repo_path(cx);
        let reading = Reading {
            mode,
            project: project.clone(),
            path: path.clone(),
            load,
        };
        match mode {
            BottomPanelMode::Reflog => {
                let view = tab.reflog_view.clone();
                let source = ReflogSource::in_view(tab, cx);
                let task = project.update(cx, |project, cx| {
                    project.reflog_async_at("HEAD".to_string(), &path, cx)
                });
                self.show_listed_view(
                    reading,
                    task,
                    move |entries, cx| {
                        view.update(cx, |view, cx| view.set_entries(entries, source, cx))
                    },
                    |error| t!("workspace.reflog.failed", error = error),
                    cx,
                );
            }
            BottomPanelMode::Bisect => {
                let view = tab.bisect_view.clone();
                let task = project.update(cx, |project, cx| project.bisect_log_async_at(&path, cx));
                self.show_listed_view(
                    reading,
                    task,
                    move |entries, cx| view.update(cx, |view, cx| view.set_entries(entries, cx)),
                    |error| t!("workspace.bisect.log_failed", error = error),
                    cx,
                );
            }
            BottomPanelMode::Submodules => {
                let view = tab.submodule_view.clone();
                let task = project.update(cx, |project, cx| project.submodules_async_at(&path, cx));
                self.show_listed_view(
                    reading,
                    task,
                    move |submodules, cx| {
                        view.update(cx, |view, cx| view.set_submodules(submodules, cx))
                    },
                    |error| t!("workspace.submodules.failed", error = error),
                    cx,
                );
            }
            BottomPanelMode::Diff
            | BottomPanelMode::Blame
            | BottomPanelMode::FileHistory
            | BottomPanelMode::GlobalSearch
            | BottomPanelMode::Worktrees => {}
        }
    }

    /// Hand what `task` reads to the view it is for.
    fn show_listed_view<T: 'static>(
        &self,
        reading: Reading,
        task: gpui::Task<anyhow::Result<T>>,
        show: impl FnOnce(T, &mut gpui::App) + 'static,
        failed: impl FnOnce(anyhow::Error) -> SharedString + 'static,
        cx: &mut Context<Self>,
    ) {
        let Reading {
            mode,
            project,
            path,
            load,
        } = reading;
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result = task.await;
            this.update(cx, |workspace, cx| {
                // Found by its project: tabs may have been closed or moved
                // while this was read.
                let Some(tab) = workspace.tabs.iter_mut().find(|tab| tab.project == project) else {
                    return;
                };
                // Another checkout came into view meanwhile, and asked for its
                // own; or the view was closed.
                let current = tab.effective_repo_path(cx) == path;
                if !current || (load == Load::Refresh && tab.bottom_panel_mode != mode) {
                    return;
                }
                match result {
                    Ok(read) => {
                        tab.bottom_panel_mode = mode;
                        show(read, cx);
                        cx.notify();
                    }
                    Err(error) if load == Load::Refresh => {
                        log::warn!("could not read {mode:?} again: {error:#}");
                    }
                    Err(error) => workspace.show_toast(failed(error), ToastKind::Error, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Whether a bisect is in progress in the checkout in view, saying so when
    /// that is not `expected`.
    fn bisecting_in_view(&mut self, expected: bool, cx: &mut Context<Self>) -> bool {
        let path = self.effective_worktree_path(cx);
        let bisecting = self
            .active_project()
            .is_some_and(|project| project.read(cx).repo_state_at(&path) == RepoState::Bisect);
        if bisecting != expected {
            let text = if bisecting {
                t!("workspace.bisect.already")
            } else {
                t!("workspace.bisect.none")
            };
            self.show_toast(text, ToastKind::Warning, cx);
        }
        bisecting
    }

    /// Start a bisect in the checkout in view.
    pub(super) fn start_bisect(&mut self, cx: &mut Context<Self>) {
        if self.bisecting_in_view(false, cx) {
            return;
        }
        let path = self.effective_worktree_path(cx);
        if let Some(project) = self.active_project().cloned() {
            project.update(cx, |project, cx| {
                project.bisect_start_at(&path, cx).detach()
            });
        }
    }

    /// Mark `oid`, or the commit checked out when it is `None`, in the bisect
    /// of the checkout in view.
    pub(super) fn mark_bisect(
        &mut self,
        mark: BisectMark,
        oid: Option<git2::Oid>,
        cx: &mut Context<Self>,
    ) {
        if !self.bisecting_in_view(true, cx) {
            return;
        }
        let path = self.effective_worktree_path(cx);
        if let Some(project) = self.active_project().cloned() {
            project.update(cx, |project, cx| {
                project.bisect_mark_at(mark, oid, &path, cx).detach()
            });
        }
    }

    /// End the bisect in the checkout in view.
    pub(super) fn end_bisect(&mut self, cx: &mut Context<Self>) {
        if !self.bisecting_in_view(true, cx) {
            return;
        }
        let path = self.effective_worktree_path(cx);
        if let Some(project) = self.active_project().cloned() {
            project.update(cx, |project, cx| {
                project.bisect_reset_at(&path, cx).detach()
            });
        }
    }

    /// Select the commit `sha` in the graph of the tab in front.
    pub(super) fn show_commit_in_graph(&mut self, sha: &str, cx: &mut Context<Self>) {
        let (Some(tab), Ok(oid)) = (self.tabs.get(self.active_tab), git2::Oid::from_str(sha))
        else {
            return;
        };
        tab.graph
            .update(cx, |graph, cx| graph.scroll_to_commit(oid, cx));
    }
}
