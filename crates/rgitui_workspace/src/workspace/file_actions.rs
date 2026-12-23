//! What the sidebar and its companion panels ask for beyond a single git
//! operation: a changed file's diff, history and blame, opening it outside the
//! app, and bringing a branch up in the graph.

use std::path::{Path, PathBuf};

use gpui::{Context, Entity, WeakEntity};
use rgitui_diff::DiffSource;
use rgitui_git::GitProject;
use rgitui_i18n::t;

use super::{BottomPanelMode, ViewCacheEntry, ViewCacheKey, Workspace};
use crate::{BranchHealthEvent, Sidebar, SidebarEvent, ToastKind};

impl Workspace {
    /// Runs the sidebar's file and folder actions.
    pub(super) fn handle_file_sidebar_event(
        &mut self,
        project: &Entity<GitProject>,
        sidebar: &Entity<Sidebar>,
        event: &SidebarEvent,
        cx: &mut Context<Self>,
    ) {
        let worktree_path = self.effective_worktree_path(cx);
        match event {
            SidebarEvent::StageFiles(paths) if !paths.is_empty() => {
                project.update(cx, |project, cx| {
                    project.stage_files_at(paths, &worktree_path, cx).detach();
                });
            }
            SidebarEvent::UnstageFiles(paths) if !paths.is_empty() => {
                project.update(cx, |project, cx| {
                    project.unstage_files_at(paths, &worktree_path, cx).detach();
                });
            }
            SidebarEvent::IgnorePath(path) => {
                project.update(cx, |project, cx| {
                    project.ignore_path_at(path, &worktree_path, cx).detach();
                });
            }
            SidebarEvent::OpenFile(path) => {
                let command = cx
                    .global::<rgitui_settings::SettingsState>()
                    .settings()
                    .editor_command
                    .clone();
                super::layout::open_editor(&worktree_path.join(path), &command);
            }
            SidebarEvent::RevealPath(path) => {
                super::layout::open_file_explorer(&folder_to_open(&worktree_path, path));
            }
            SidebarEvent::ShowFileHistory { path, staged } => {
                sidebar.update(cx, |sidebar, cx| sidebar.mark_file(path, *staged, cx));
                self.show_working_file(sidebar, path, *staged, Some(FileView::History), cx);
            }
            SidebarEvent::ShowFileBlame { path, staged } => {
                sidebar.update(cx, |sidebar, cx| sidebar.mark_file(path, *staged, cx));
                self.show_working_file(sidebar, path, *staged, Some(FileView::Blame), cx);
            }
            _ => {}
        }
    }

    /// The sidebar of the tab in front.
    pub(crate) fn active_sidebar(&self) -> Option<Entity<Sidebar>> {
        Some(self.tabs.get(self.active_tab)?.sidebar.clone())
    }

    /// Brings the tip of local branch `name` up in the graph, with the branch
    /// selected in the sidebar.
    pub(super) fn reveal_branch(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let Ok(oid) = tab.project.read(cx).resolve_branch_to_oid(name) else {
            log::warn!("Could not resolve branch '{name}' to a commit");
            return;
        };
        tab.sidebar.update(cx, |sidebar, cx| {
            sidebar.mark_branch(name.to_string(), cx);
            sidebar.selection_leads_to(oid);
        });
        tab.graph
            .update(cx, |graph, cx| graph.scroll_to_commit(oid, cx));
    }

    /// Handles a row action of the Branch Health panel.
    pub(super) fn handle_branch_health_event(
        &mut self,
        event: &BranchHealthEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            BranchHealthEvent::Reveal(name) => self.reveal_branch(name, cx),
            BranchHealthEvent::Checkout(name) => {
                let worktree_path = self.effective_worktree_path(cx);
                if let Some(tab) = self.tabs.get(self.active_tab) {
                    tab.project.update(cx, |project, cx| {
                        project
                            .checkout_branch_at(name, &worktree_path, cx)
                            .detach();
                    });
                }
            }
            BranchHealthEvent::Delete(name) => self.confirm_branch_delete(name.clone(), cx),
        }
    }

    /// Shows the diff of a changed file of the checkout in view and then, when
    /// asked for, its history or blame in the diff's place.
    pub(super) fn show_working_file(
        &mut self,
        sidebar: &Entity<Sidebar>,
        path: &str,
        staged: bool,
        then: Option<FileView>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter().find(|tab| &tab.sidebar == sidebar) else {
            return;
        };
        let viewer = tab.diff_viewer.clone();
        let repo_path = tab.effective_repo_path(cx);
        let path = path.to_string();
        let file = PathBuf::from(&path);
        let source = DiffSource::working_tree(staged);
        let request_generation = viewer.update(cx, |viewer, cx| {
            viewer.set_diff_loading(path.clone(), source.clone(), cx)
        });
        super::events::show_file_in_details(self, sidebar, &path, staged, cx);
        let options = super::events::diff_content_options(cx);
        let sidebar = sidebar.downgrade();

        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result =
                cx.background_executor()
                    .spawn(async move {
                        rgitui_git::compute_file_diff(&repo_path, &file, staged, options)
                    })
                    .await;
            let shown = viewer.update(cx, |viewer, cx| {
                if viewer.generation() != request_generation
                    || viewer.file_path() != Some(path.as_str())
                {
                    return false;
                }
                match result {
                    Ok(diff) => {
                        viewer.set_diff(diff, path.clone(), source, cx);
                        true
                    }
                    Err(error) => {
                        log::error!("Failed to get diff: {}", error);
                        viewer.set_error(
                            rgitui_i18n::t!(
                                "diff.error.file",
                                path = path,
                                error = rgitui_git::error_text(&error)
                            ),
                            cx,
                        );
                        false
                    }
                }
            });
            // A new diff brings the panel back to the diff, so the view asked
            // for opens once that has happened.
            if let Some(view) = then.filter(|_| shown) {
                this.update(cx, |this, cx| this.show_file_view(view, sidebar, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Opens the history or blame of the file whose diff is on screen.
    fn show_file_view(
        &mut self,
        view: FileView,
        sidebar: WeakEntity<Sidebar>,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.shown_file_key(&sidebar, cx) else {
            return;
        };
        let (repo, file) = (key.repo_path.clone(), PathBuf::from(&key.file_path));
        let loaded = cx.background_executor().spawn(async move {
            match view {
                FileView::Blame => rgitui_git::compute_blame(&repo, &file, None).map(Loaded::Blame),
                FileView::History => {
                    rgitui_git::compute_file_history_at(&repo, &file, 50, None).map(Loaded::History)
                }
            }
        });
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let loaded = loaded.await;
            this.update(cx, |this, cx| {
                // Unless the user has moved on to something else meanwhile.
                if this.shown_file_key(&sidebar, cx).as_ref() == Some(&key) {
                    this.finish_file_view(&sidebar, key, loaded, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The key of the file on screen in `sidebar`'s tab.
    fn shown_file_key(
        &self,
        sidebar: &WeakEntity<Sidebar>,
        cx: &gpui::App,
    ) -> Option<ViewCacheKey> {
        let sidebar = sidebar.upgrade()?;
        let tab = self.tabs.iter().find(|tab| tab.sidebar == sidebar)?;
        tab.current_view_cache_key(cx)
    }

    fn finish_file_view(
        &mut self,
        sidebar: &WeakEntity<Sidebar>,
        key: ViewCacheKey,
        loaded: anyhow::Result<Loaded>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = sidebar
            .upgrade()
            .and_then(|sidebar| self.tabs.iter_mut().find(|tab| tab.sidebar == sidebar))
        else {
            return;
        };
        let path = key.file_path.clone();
        match loaded {
            Ok(Loaded::Blame(lines)) if !lines.is_empty() => {
                if let Ok(mut cache) = tab.caches.blame.lock() {
                    cache.insert(key, ViewCacheEntry::Ready(lines.clone()));
                }
                tab.blame_view
                    .update(cx, |view, cx| view.set_blame(lines, path, cx));
                tab.bottom_panel_mode = BottomPanelMode::Blame;
            }
            Ok(Loaded::History(commits)) if !commits.is_empty() => {
                if let Ok(mut cache) = tab.caches.history.lock() {
                    cache.insert(key, ViewCacheEntry::Ready(commits.clone()));
                }
                tab.file_history_view
                    .update(cx, |view, cx| view.set_history(commits, path, cx));
                tab.bottom_panel_mode = BottomPanelMode::FileHistory;
            }
            other => {
                if let Err(error) = other {
                    log::warn!("No history or blame for {path}: {error:#}");
                }
                let message = t!("workspace.file.nothing_committed", path = path);
                self.show_toast(message, ToastKind::Info, cx);
            }
        }
        cx.notify();
    }
}

/// What can be shown of a file in its diff's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FileView {
    History,
    Blame,
}

enum Loaded {
    Blame(Vec<rgitui_git::BlameLine>),
    History(Vec<rgitui_git::CommitInfo>),
}

/// The folder a file manager is opened on for `path`: the one it is in, or
/// itself when it is a folder. No file manager selects a file on every system.
fn folder_to_open(worktree: &Path, path: &str) -> PathBuf {
    let full = worktree.join(path);
    if full.is_dir() {
        return full;
    }
    full.parent().map_or(full.clone(), Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_opens_the_folder_it_is_in_and_a_folder_itself() {
        let repo = rgitui_test_support::TempRepo::init();
        repo.write_file("src/a.rs", "");
        let src = repo.path().join("src");
        assert_eq!(folder_to_open(repo.path(), "src"), src);
        assert_eq!(folder_to_open(repo.path(), "src/a.rs"), src);
        assert_eq!(folder_to_open(repo.path(), "a.rs"), repo.path());
    }
}
