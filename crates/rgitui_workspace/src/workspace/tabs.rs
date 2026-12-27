use std::path::{Path, PathBuf};

use anyhow::Result;
use gpui::prelude::*;
use gpui::Context;
use rgitui_git::GitProject;
use rgitui_i18n::{msg, t, tp};
use rgitui_settings::{LayoutSettings, StoredWorkspace};

use crate::command_palette::CommandContext;
use crate::ToastKind;

use super::{BottomPanelMode, ProjectTab, RightPanelMode, Workspace};

/// A repository of the open workspace that could not be opened, such as one on
/// a drive that is not connected. It is kept in the saved workspace, where it
/// was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnavailableRepo {
    pub path: PathBuf,
    /// Its place among the workspace's repositories.
    pub position: usize,
}

/// The repositories to save for a workspace: the `open` ones in the order of
/// their tabs, with those that could not be opened back in their places.
fn with_unavailable(mut open: Vec<PathBuf>, unavailable: &[UnavailableRepo]) -> Vec<PathBuf> {
    for repo in unavailable {
        if !open.contains(&repo.path) {
            open.insert(repo.position.min(open.len()), repo.path.clone());
        }
    }
    open
}

/// The tab in front once the one at `closed` is gone, leaving `remaining`. It
/// stays the same tab unless that was the one closed; then it is the next one,
/// or the last.
fn active_after_close(active: usize, closed: usize, remaining: usize) -> usize {
    let active = if closed < active { active - 1 } else { active };
    active.min(remaining.saturating_sub(1))
}

impl Workspace {
    /// Open a repository as a new tab.
    pub fn open_repo(&mut self, path: PathBuf, cx: &mut Context<Self>) -> Result<()> {
        self.open_tab(path, cx)?;
        self.persist_workspace_snapshot(cx);
        Ok(())
    }

    /// [`Self::open_repo`] without saving the workspace.
    fn open_tab(&mut self, path: PathBuf, cx: &mut Context<Self>) -> Result<()> {
        // Normalise UNC/WSL2 paths on Windows before any validation or open.
        let path = rgitui_git::normalize_repo_path(path);
        log::info!("open_repo: path={}", path.display());
        if self.show_open_repo(&path, cx) {
            return Ok(());
        }

        if !path.exists() {
            anyhow::bail!(
                "{}",
                t!("workspace.open.missing", path = path.display().to_string())
            );
        }

        let commit_limit = cx
            .try_global::<rgitui_settings::SettingsState>()
            .map(|s| s.settings().commit_limit)
            .unwrap_or(1000);

        let mut open_error: Option<String> = None;
        let project = cx.new(
            |cx| match GitProject::open(path.clone(), commit_limit, cx) {
                Ok(p) => p,
                Err(e) => {
                    log::error!("Failed to open git project at {}: {}", path.display(), e);
                    open_error = Some(
                        t!("workspace.open.failed", error = rgitui_git::error_text(&e)).to_string(),
                    );
                    GitProject::empty_at(path.clone())
                }
            },
        );
        if let Some(err) = open_error {
            anyhow::bail!("{}", err);
        }
        // git resolves symbolic links and short Windows names, so only now is
        // the path the one another tab of this repository goes by.
        let resolved = project.read(cx).repo_path().to_path_buf();
        if self.show_open_repo(&resolved, cx) {
            return Ok(());
        }
        // Refresh is orchestrated by the caller to prioritize the active tab.

        let graph = cx.new(rgitui_graph::GraphView::new);
        let diff_viewer = cx.new(rgitui_diff::DiffViewer::new);
        // The viewer renders Markdown previews with this crate's renderer,
        // which it sits below and cannot name.
        let preview_renderer = std::rc::Rc::new(crate::markdown_preview::PreviewRenderer::new(cx));
        diff_viewer.update(cx, |viewer, _| {
            viewer.set_markdown_renderer(preview_renderer)
        });
        let blame_view = cx.new(crate::BlameView::new);
        let file_history_view = cx.new(crate::FileHistoryView::new);
        let reflog_view = cx.new(crate::ReflogView::new);
        let bisect_view = cx.new(crate::BisectView::new);
        let submodule_view = cx.new(crate::SubmoduleView::new);
        let detail_panel = cx.new(crate::DetailPanel::new);
        let detail_split = self.layout.detail_metadata_height;
        detail_panel.update(cx, |panel, cx| panel.set_metadata_height(detail_split, cx));
        let sidebar = cx.new(crate::Sidebar::new);
        let commit_panel = cx.new(crate::CommitPanel::new);
        let toolbar = cx.new(|_cx| crate::Toolbar::new());
        let global_search_view = cx.new(crate::GlobalSearchView::new);

        let caches = super::ViewCaches::new();
        let diff_prefetch = super::events::DiffPrefetchScheduler::new(caches.diff.clone());

        // Set up subscriptions for child component events
        let mut subscriptions = vec![super::events::subscribe_project(
            cx,
            super::events::ProjectSubscriptions {
                project: &project,
                graph: &graph,
                sidebar: &sidebar,
                diff_viewer: &diff_viewer,
                detail_panel: &detail_panel,
                toolbar: &toolbar,
                diff_cache: caches.diff.clone(),
                diff_prefetch: diff_prefetch.clone(),
            },
        )];
        subscriptions.extend([
            super::events::subscribe_sidebar(cx, &project, &sidebar, &diff_viewer, &detail_panel),
            super::events::subscribe_graph(
                cx,
                &project,
                &graph,
                &diff_viewer,
                &detail_panel,
                caches.diff.clone(),
                diff_prefetch,
            ),
            super::events::subscribe_detail_panel(cx, &project, &diff_viewer, &detail_panel),
            super::events::subscribe_diff_viewer(cx, &project, &diff_viewer, caches.clone()),
            super::events::subscribe_commit_panel(cx, &project, &self.ai.clone(), &commit_panel),
            super::events::subscribe_toolbar(cx, &project, &toolbar),
            super::events::subscribe_blame_view(cx, &blame_view, &graph),
            super::events::subscribe_file_history_view(cx, &file_history_view, &graph),
            super::events::subscribe_reflog_view(cx, &project, &reflog_view, &graph),
            super::events::subscribe_bisect_view(cx, &bisect_view, &graph),
            super::events::subscribe_submodule_view(cx, &submodule_view, &project),
            super::events::subscribe_global_search(cx, &global_search_view),
        ]);

        // Initial sync
        {
            let (
                commits,
                has_more,
                init_status,
                branches,
                tags,
                remotes,
                stashes,
                worktrees,
                staged_count,
                authors,
                selected_worktree_path,
            ) = {
                let proj = project.read(cx);
                let commits = proj.recent_commits_arc();
                let has_more = proj.has_more_commits();
                let init_status = proj.status_arc();
                let branches = proj.branches().to_vec();
                let tags = proj.tags().to_vec();
                let remotes = proj.remotes().to_vec();
                let stashes = proj.stashes().to_vec();
                let worktrees = proj.worktrees().to_vec();
                let staged_count = init_status.staged.len();
                let mut seen = std::collections::HashSet::new();
                let authors: Vec<String> = commits
                    .iter()
                    .filter(|c| seen.insert(c.author.email.as_str()))
                    .map(|c| c.author.email.clone())
                    .collect();
                (
                    commits,
                    has_more,
                    init_status,
                    branches,
                    tags,
                    remotes,
                    stashes,
                    worktrees,
                    staged_count,
                    authors,
                    proj.repo_path().to_path_buf(),
                )
            };
            crate::avatar_resolver::resolve_avatars(authors, cx);
            let worktree_graph_infos = super::events::build_worktree_graph_infos(&worktrees);
            let head_detached = project.read(cx).is_head_detached();
            let on_github = crate::github_remote::GithubRemotes::new(&remotes)
                .own()
                .is_some();
            let unpushed_commits = project.read(cx).unpushed_commits_arc();
            graph.update(cx, |g, cx| {
                g.set_commits(commits, cx);
                g.set_unpushed_commits(unpushed_commits, cx);
                g.set_head_detached(head_detached, cx);
                g.set_on_github(on_github, cx);
                g.set_all_loaded(!has_more, cx);
                g.set_worktree_statuses(worktree_graph_infos, cx);
            });

            let sections = self.layout.sidebar_sections.clone();
            sidebar.update(cx, |s, cx| {
                s.set_expanded_section_ids(sections.as_deref(), cx);
                s.update_branches(branches, cx);
                s.update_tags(tags, cx);
                s.update_remotes(remotes, cx);
                s.update_stashes(stashes, cx);
                s.update_worktrees(worktrees, cx);
                s.update_status(init_status.staged.clone(), init_status.unstaged.clone(), cx);
                s.set_selected_worktree_by_path(Some(&selected_worktree_path), cx);
            });

            commit_panel.update(cx, |cp, cx| cp.set_staged_count(staged_count, cx));
        }

        // No ahead/behind pass here: the project has loaded no branches yet,
        // so it would run `git for-each-ref` and two history walks with nothing
        // to apply them to. `GitProject::refresh` starts one once its first
        // phase has the branches.

        let github_data = self.github_data.clone();
        let issues_panel = cx.new({
            let github_data = github_data.clone();
            move |cx| crate::IssuesPanel::new(cx, github_data)
        });
        let workspace_weak = cx.entity().downgrade();
        let prs_panel = cx.new(move |cx| crate::PrsPanel::new(cx, github_data));
        subscriptions.push(Self::subscribe_prs_panel(&prs_panel, cx));
        subscriptions.push(Self::subscribe_issues_panel(&issues_panel, cx));
        let project_weak = project.downgrade();
        let branch_health_panel =
            cx.new(|cx| crate::BranchHealthPanel::new(cx, project_weak.clone()));
        subscriptions.push(cx.subscribe(
            &branch_health_panel,
            |this, _, event: &crate::BranchHealthEvent, cx| {
                this.handle_branch_health_event(event, cx);
            },
        ));
        let stashes_panel =
            cx.new(|cx| crate::StashesPanel::new(cx, project_weak, workspace_weak.clone()));

        // Configure issues and PRs panels with GitHub remote info and token.
        self.configure_github_panels(&project, &issues_panel, &prs_panel, cx);

        let worktrees_panel = cx.new(crate::worktrees_panel::WorktreesPanel::new);
        subscriptions.push(cx.subscribe(
            &worktrees_panel,
            |this, _, event: &crate::worktrees_panel::WorktreesPanelEvent, cx| {
                this.handle_worktrees_panel_event(event, cx);
            },
        ));

        let name = project.read(cx).repo_name().to_string();
        self.tabs.push(ProjectTab {
            name,
            project,
            graph,
            diff_viewer,
            blame_view,
            file_history_view,
            reflog_view,
            bisect_view,
            submodule_view,
            detail_panel,
            sidebar,
            commit_panel,
            toolbar,
            issues_panel,
            prs_panel,
            branch_health_panel,
            stashes_panel,
            global_search_view,
            right_panel_mode: RightPanelMode::from_settings(self.layout.right_panel_tab),
            bottom_panel_mode: BottomPanelMode::Diff,
            caches,
            inspecting_worktree: None,
            operations: Default::default(),
            shown_change: None,
            wanted_file: None,
            seen_worktrees: crate::worktree_seen::SeenWorktrees::default(),
            unseen_worktrees: std::collections::HashSet::new(),
            worktrees_panel,
            _subscriptions: subscriptions.into(),
        });
        // The initial sync above already showed the new tab's state, so only
        // which project is in front changes.
        self.active_tab = self.tabs.len() - 1;
        self.home_visible = false;
        self.mark_active_project(cx);
        log::info!("open_repo: opened as tab {}", self.tabs.len() - 1);
        self.unavailable_repos.retain(|repo| repo.path != path);
        self.layout
            .project_tab_scroll
            .scroll_to_item(self.active_tab);
        self.update_command_context(cx);

        cx.notify();
        Ok(())
    }

    /// Bring the tab of the repository at `path` to the front, if it has one.
    fn show_open_repo(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.project.read(cx).repo_path() == path)
        else {
            return false;
        };
        log::debug!("open_repo: already open at tab {}", index);
        self.home_visible = false;
        self.set_active_tab(index, cx);
        true
    }

    /// Bring tab `index` to the front.
    ///
    /// Every tab switch goes through here. The project in front refreshes on
    /// filesystem events and the rest only note them; the tab coming forward
    /// is brought up to date with whatever arrived while it was behind, and
    /// the command palette's conditions are rebuilt for it.
    pub fn set_active_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let previous = self.active_tab;
        self.active_tab = index;
        if previous != index {
            if let Some(tab) = self.tabs.get(previous) {
                tab.diff_viewer
                    .update(cx, |viewer, cx| viewer.release_background_memory(cx));
            }
            self.schedule_layout_save(cx);
        }
        self.mark_active_project(cx);
        self.dismiss_covered_toasts(cx);
        self.layout.project_tab_scroll.scroll_to_item(index);
        // Refreshes that landed while the tab was behind were not shown
        // (`subscribe_project` skips them); replaying the event shows the
        // project as it is now.
        self.tabs[index].project.update(cx, |_, cx| {
            cx.emit(rgitui_git::GitProjectEvent::StatusChanged)
        });
        self.update_command_context(cx);
        cx.notify();
    }

    /// Tell each project whether its tab is the one in front.
    fn mark_active_project(&mut self, cx: &mut Context<Self>) {
        let active = self.active_tab;
        for (index, tab) in self.tabs.iter().enumerate() {
            tab.project
                .update(cx, |project, _| project.set_active(index == active));
        }
    }

    /// Build the current command context from the active tab's project state.
    fn build_command_context(&self, cx: &Context<Self>) -> CommandContext {
        let idx = self.active_tab.min(self.tabs.len().saturating_sub(1));
        let Some(tab) = self.tabs.get(idx) else {
            return CommandContext::none();
        };
        let proj = tab.project.read(cx);
        // The commands act on the checkout being looked at.
        let (status, worktree_path) = super::events::active_worktree_status(tab, proj);
        let has_token = tab.prs_panel.read(cx).github_token().is_some();
        CommandContext::from_parts(
            !proj.remotes().is_empty(),
            !status.staged.is_empty() || !status.unstaged.is_empty(),
            proj.repo_state_at(&worktree_path),
            !proj.stashes().is_empty(),
            !status.staged.is_empty(),
            has_token,
        )
        .with_undo(self.undo_count() > 0)
        .with_untracked(self.changed_file_counts(cx).1 > 0)
        .with_multi_commit_selection(tab.graph.read(cx).selected_commit_count() > 1)
        // Another worktree's is looked up when the command runs.
        .with_previous_branch(tab.inspecting_worktree.is_some() || proj.previous_branch().is_some())
        .with_ai_ready(
            cx.try_global::<rgitui_settings::SettingsState>()
                .is_some_and(|state| {
                    let settings = state.settings();
                    settings.ai.enabled
                        && rgitui_ai::ai_credentials_ready(&settings.ai, state.has_ai_api_key())
                }),
        )
    }

    /// Update the command palette's context with fresh data from the active tab.
    /// Call this after refresh operations so predicates stay accurate.
    pub fn update_command_context(&mut self, cx: &mut Context<Self>) {
        let ctx = self.build_command_context(cx);
        let undo = self.undo_stack.latest().map(|entry| entry.label.clone());
        self.overlays.command_palette.update(cx, |cp, _cx| {
            cp.set_context(ctx);
            cp.set_undo_label(undo);
        });
    }

    /// Refresh the tab in front: what opening one more repository needs,
    /// without reloading every tab that was already open.
    pub fn refresh_active_tab(&self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let task = tab.project.update(cx, |project, cx| project.refresh(cx));
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            if let Err(e) = task.await {
                log::error!("Active tab refresh failed: {}", e);
            }
            if let Some(ws) = this.upgrade() {
                cx.update(|cx| ws.update(cx, |ws, cx| ws.update_command_context(cx)));
            }
        })
        .detach();
    }

    /// Refresh all tabs, active tab first. Once the active tab completes,
    /// the remaining tabs start refreshing in parallel.
    pub fn refresh_all_tabs_prioritized(&self, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let active = self.active_tab.min(self.tabs.len() - 1);

        // Collect project entities for inactive tabs
        let inactive_projects: Vec<gpui::Entity<rgitui_git::GitProject>> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != active)
            .map(|(_, tab)| tab.project.clone())
            .collect();

        // Start active tab refresh; when it completes, start the rest
        let active_project = self.tabs[active].project.clone();
        let task = active_project.update(cx, |proj, cx| proj.refresh(cx));

        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            if let Err(e) = task.await {
                log::error!("Active tab refresh failed: {}", e);
            }

            // Update command context so predicates (has_stashes, has_changes, etc.)
            // reflect the refreshed state before user opens command palette.
            if let Some(ws) = this.upgrade() {
                cx.update(|cx| {
                    ws.update(cx, |ws, cx| {
                        ws.update_command_context(cx);
                    });
                });
            }

            // Now refresh remaining tabs in parallel
            for proj in inactive_projects {
                cx.update(|cx| {
                    proj.update(cx, |proj, cx| {
                        proj.refresh(cx).detach();
                    });
                });
            }
        })
        .detach();
    }

    pub fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        log::info!("close_tab: index={}", index);
        if index < self.tabs.len() {
            let closed = self.tabs.remove(index);
            self.release_tabs([closed], cx);
            let was_in_front = index == self.active_tab;
            self.active_tab = active_after_close(self.active_tab, index, self.tabs.len());
            if was_in_front {
                self.set_active_tab(self.active_tab, cx);
            }
            self.save_workspace_state(cx);
            if self.tabs.is_empty() {
                self.show_home(cx);
            }
            cx.notify();
        }
    }

    /// Close every tab but the one at `index`, which comes to the front.
    pub(super) fn close_other_tabs(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let kept = self.tabs.remove(index);
        let closed = std::mem::replace(&mut self.tabs, vec![kept]);
        self.release_tabs(closed, cx);
        self.set_active_tab(0, cx);
        self.save_workspace_state(cx);
        cx.notify();
    }

    /// Let go of the repositories of `tabs`, which are no longer open.
    pub(super) fn release_tabs(
        &mut self,
        tabs: impl IntoIterator<Item = ProjectTab>,
        cx: &mut Context<Self>,
    ) {
        for tab in tabs {
            // An operation still running keeps the project for a moment; it
            // has no reason to refresh by then.
            tab.project
                .update(cx, |project, _| project.set_active(false));
            self.forget_network_activity(&tab.project);
            self.last_fetched.remove(&tab.project.entity_id());
            self.toast_layer.update(cx, |layer, cx| {
                for toast in &tab.operations.failure_toasts {
                    layer.dismiss_toast(toast.id, cx);
                }
            });
        }
    }

    pub fn restore_workspace_snapshot(
        &mut self,
        snapshot: StoredWorkspace,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        log::info!(
            "restoring workspace '{}' with {} repos",
            snapshot.name,
            snapshot.repos.len()
        );

        let closed = std::mem::take(&mut self.tabs);
        self.release_tabs(closed, cx);
        self.active_tab = 0;
        self.active_workspace_id = Some(snapshot.id.clone());
        self.apply_layout_settings(&snapshot.layout);

        let mut unavailable = Vec::new();
        let mut in_front = 0;
        for (position, repo_path) in snapshot.repos.iter().enumerate() {
            match self.open_tab(repo_path.clone(), cx) {
                // Taken from the tab just opened: its path need not be spelled
                // the way the workspace has it.
                Ok(()) if position == snapshot.active_repo_index => in_front = self.active_tab,
                Ok(()) => {}
                Err(error) => {
                    unavailable.push(UnavailableRepo {
                        path: repo_path.clone(),
                        position,
                    });
                    log::error!(
                        "Failed to restore repo '{}' from workspace '{}': {}",
                        repo_path.display(),
                        snapshot.name,
                        error
                    );
                }
            }
        }

        if self.tabs.is_empty() {
            self.active_workspace_id = None;
            self.unavailable_repos.clear();
            self.show_home(cx);
            anyhow::bail!(
                "{}",
                t!("workspace.restore.no_repositories", name = snapshot.name)
            );
        }

        self.active_tab = in_front;
        self.mark_active_project(cx);
        self.layout
            .project_tab_scroll
            .scroll_to_item(self.active_tab);
        self.unavailable_repos = unavailable;
        self.report_unavailable_repos(cx);

        self.refresh_all_tabs_prioritized(cx);

        self.set_status_message(
            msg!("workspace.status.opened", name = snapshot.name.clone()),
            cx,
        );
        self.persist_workspace_snapshot(cx);
        cx.notify();
        Ok(())
    }

    /// Say which repositories of the workspace just opened are missing, and
    /// offer to take them out of it.
    fn report_unavailable_repos(&mut self, cx: &mut Context<Self>) {
        if self.unavailable_repos.is_empty() {
            return;
        }
        let names = self
            .unavailable_repos
            .iter()
            .map(|repo| match repo.path.file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                None => repo.path.display().to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let reported = self.active_workspace_id.clone();
        let workspace = cx.weak_entity();
        self.show_toast_with_action(
            tp!(
                "workspace.restore.unavailable",
                self.unavailable_repos.len(),
                names = names
            ),
            ToastKind::Warning,
            t!("workspace.restore.forget_unavailable"),
            move |_, _, cx| {
                workspace
                    .update(cx, |this, cx| {
                        if this.active_workspace_id == reported {
                            this.unavailable_repos.clear();
                            this.persist_workspace_snapshot(cx);
                        }
                    })
                    .ok();
            },
            cx,
        );
    }

    /// Reopens the workspace used last: the active one, or the most recently
    /// opened one when going home or closing every tab left none active.
    pub(super) fn restore_last_workspace(&mut self, cx: &mut Context<Self>) {
        let id = cx
            .try_global::<rgitui_settings::SettingsState>()
            .and_then(|settings| settings.most_recent_workspace())
            .map(|workspace| workspace.id.clone());

        match id {
            Some(id) => self.switch_workspace(&id, cx),
            None => self.show_toast(t!("workspace.restore.none"), ToastKind::Info, cx),
        }
    }

    pub(super) fn current_layout_settings(&self) -> LayoutSettings {
        self.layout.to_settings()
    }

    pub(super) fn apply_layout_settings(&mut self, layout: &LayoutSettings) {
        self.layout.apply(layout);
    }

    /// Put every tab's details panel at the layout's split between the
    /// commit's details and its changed files.
    pub(super) fn sync_detail_split(&self, cx: &mut Context<Self>) {
        let height = self.layout.detail_metadata_height;
        for tab in &self.tabs {
            tab.detail_panel
                .update(cx, |panel, cx| panel.set_metadata_height(height, cx));
        }
    }

    pub(super) fn persist_workspace_snapshot(&mut self, cx: &mut Context<Self>) {
        let repos: Vec<PathBuf> = self
            .tabs
            .iter()
            .map(|t| t.project.read(cx).repo_path().to_path_buf())
            .collect();

        if cx.try_global::<rgitui_settings::SettingsState>().is_none() {
            return;
        }

        let in_front = repos.get(self.active_tab).cloned();
        let settings = cx.global_mut::<rgitui_settings::SettingsState>();
        settings.add_open_repos(&repos, self.active_tab);

        let repos = with_unavailable(repos, &self.unavailable_repos);
        let active = in_front
            .and_then(|path| repos.iter().position(|repo| *repo == path))
            .unwrap_or(0);
        if let Some(workspace_id) = settings.save_workspace_snapshot(
            self.active_workspace_id.as_deref(),
            repos,
            active,
            self.current_layout_settings(),
        ) {
            self.active_workspace_id = Some(workspace_id);
        }

        if let Err(error) = settings.save() {
            log::error!("Failed to persist workspace snapshot: {}", error);
        }
    }

    pub(super) fn clear_active_workspace_state(&mut self, cx: &mut Context<Self>) {
        self.active_workspace_id = None;
        self.unavailable_repos.clear();
        self.status_message = None;

        if cx.try_global::<rgitui_settings::SettingsState>().is_some() {
            let settings = cx.global_mut::<rgitui_settings::SettingsState>();
            settings.clear_active_workspace();
            if let Err(error) = settings.save() {
                log::error!("Failed to clear active workspace: {}", error);
            }
        }
    }

    /// Persist the current set of open repo paths and layout to settings.
    pub(super) fn save_workspace_state(&mut self, cx: &mut Context<Self>) {
        self.save_layout(cx);
        if self.tabs.is_empty() {
            self.clear_active_workspace_state(cx);
        } else {
            self.persist_workspace_snapshot(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestApp;
    use rgitui_test_support::TempRepo;

    #[test]
    fn closing_another_tab_keeps_the_one_in_front() {
        // Tabs a, b and c, with b in front.
        assert_eq!(active_after_close(1, 0, 2), 0);
        assert_eq!(active_after_close(1, 2, 2), 1);
    }

    #[test]
    fn closing_the_tab_in_front_shows_the_next_or_the_last() {
        assert_eq!(active_after_close(1, 1, 2), 1);
        assert_eq!(active_after_close(2, 2, 2), 1);
        assert_eq!(active_after_close(0, 0, 0), 0);
    }

    fn unavailable(path: &str, position: usize) -> UnavailableRepo {
        UnavailableRepo {
            path: PathBuf::from(path),
            position,
        }
    }

    #[test]
    fn a_repository_that_could_not_be_opened_keeps_its_place() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            with_unavailable(
                paths(&["b", "d"]),
                &[unavailable("a", 0), unavailable("c", 2)]
            ),
            paths(&["a", "b", "c", "d"])
        );
        assert_eq!(
            with_unavailable(paths(&["a"]), &[unavailable("z", 5)]),
            paths(&["a", "z"])
        );
        assert_eq!(
            with_unavailable(paths(&["a"]), &[unavailable("a", 1)]),
            paths(&["a"])
        );
    }

    /// Listeners used to outlive the tab they were set up for, and each held
    /// the project: a closed repository stayed open and watched until quit.
    #[test]
    fn closing_a_tab_lets_go_of_its_repository() {
        let repos = [TempRepo::with_commits(1), TempRepo::with_commits(1)];
        let mut app = TestApp::new();
        app.update(|cx| {
            rgitui_settings::init_test(cx);
            rgitui_theme::init(cx);
        });
        let workspace = app.update(|cx| cx.new(Workspace::new));
        let closed = app.update(|cx| {
            workspace.update(cx, |workspace, cx| {
                for repo in &repos {
                    workspace.open_repo(repo.path().to_path_buf(), cx).unwrap();
                }
                let tab = &workspace.tabs[0];
                let closed = (
                    tab.project.downgrade(),
                    tab.graph.downgrade(),
                    tab.diff_viewer.downgrade(),
                    tab.commit_panel.downgrade(),
                );
                workspace.close_tab(0, cx);
                assert_eq!(workspace.active_tab, 0);
                closed
            })
        });
        app.run_until_parked();
        assert!(closed.0.upgrade().is_none(), "the project is still held");
        assert!(closed.1.upgrade().is_none(), "the graph is still held");
        assert!(
            closed.2.upgrade().is_none(),
            "the diff viewer is still held"
        );
        assert!(
            closed.3.upgrade().is_none(),
            "the commit panel is still held"
        );
    }
}
