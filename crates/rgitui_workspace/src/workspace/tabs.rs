use anyhow::Result;
use gpui::prelude::*;
use gpui::Context;
use rgitui_git::GitProject;
use rgitui_i18n::Message;
use rgitui_settings::{LayoutSettings, StoredWorkspace};

use crate::command_palette::CommandContext;
use crate::ToastKind;

use super::{BottomPanelMode, ProjectTab, RightPanelMode, Workspace};

impl Workspace {
    /// Open a repository as a new tab.
    pub fn open_repo(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) -> Result<()> {
        // Normalise UNC/WSL2 paths on Windows before any validation or open.
        let path = rgitui_git::normalize_repo_path(path);
        log::info!("open_repo: path={}", path.display());
        // Check if already open
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|t| t.project.read(cx).repo_path() == path)
        {
            log::debug!("open_repo: already open at tab {}", idx);
            self.set_active_tab(idx, cx);
            return Ok(());
        }

        if !path.exists() {
            anyhow::bail!("Path does not exist: {}", path.display());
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
                    open_error = Some(format!("Failed to open repository: {}", e));
                    GitProject::empty_at(path.clone())
                }
            },
        );
        if let Some(err) = open_error {
            anyhow::bail!("{}", err);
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
        let sidebar = cx.new(crate::Sidebar::new);
        let commit_panel = cx.new(crate::CommitPanel::new);
        let toolbar = cx.new(|_cx| crate::Toolbar::new());
        let global_search_view = cx.new(crate::GlobalSearchView::new);

        // Set the repo name on the sidebar header
        let repo_display_name = project.read(cx).repo_name().to_string();
        sidebar.update(cx, |s, cx| {
            s.set_repo_name(repo_display_name, cx);
        });

        let caches = super::ViewCaches::new();
        let diff_prefetch = super::events::DiffPrefetchScheduler::new(caches.diff.clone());

        // Set up subscriptions for child component events
        super::events::subscribe_project(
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
        );
        super::events::subscribe_sidebar(cx, &project, &sidebar, &diff_viewer, &detail_panel);
        super::events::subscribe_graph(
            cx,
            &project,
            &graph,
            &diff_viewer,
            &detail_panel,
            caches.diff.clone(),
            diff_prefetch,
        );
        super::events::subscribe_detail_panel(cx, &project, &diff_viewer, &detail_panel);
        super::events::subscribe_diff_viewer(cx, &project, &diff_viewer, caches.clone());
        super::events::subscribe_commit_panel(cx, &project, &self.ai.clone(), &commit_panel);
        super::events::subscribe_toolbar(cx, &project, &toolbar);
        super::events::subscribe_blame_view(cx, &blame_view, &graph);
        super::events::subscribe_file_history_view(cx, &file_history_view, &graph);
        super::events::subscribe_reflog_view(cx, &project, &reflog_view, &graph);
        super::events::subscribe_bisect_view(cx, &project, &bisect_view, &graph);
        super::events::subscribe_submodule_view(cx, &submodule_view, &project);
        super::events::subscribe_global_search(cx, &global_search_view);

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
            graph.update(cx, |g, cx| {
                g.set_commits(commits, cx);
                g.set_head_detached(head_detached, cx);
                g.set_all_loaded(!has_more, cx);
                g.set_worktree_statuses(worktree_graph_infos, cx);
            });

            sidebar.update(cx, |s, cx| {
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
        let prs_workspace = workspace_weak.clone();
        let prs_panel =
            cx.new(move |cx| crate::PrsPanel::new(cx, prs_workspace, github_data.clone()));
        let project_weak = project.downgrade();
        let branch_health_panel =
            cx.new(|cx| crate::BranchHealthPanel::new(cx, project_weak.clone()));
        let stashes_panel =
            cx.new(|cx| crate::StashesPanel::new(cx, project_weak, workspace_weak.clone()));

        // Configure issues and PRs panels with GitHub remote info and token.
        self.configure_github_panels(&project, &issues_panel, &prs_panel, cx);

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
            right_panel_mode: RightPanelMode::Details,
            bottom_panel_mode: BottomPanelMode::Diff,
            caches,
            inspecting_worktree: None,
        });
        // The initial sync above already showed the new tab's state, so only
        // which project is in front changes.
        self.active_tab = self.tabs.len() - 1;
        self.mark_active_project(cx);
        log::info!("open_repo: opened as tab {}", self.tabs.len() - 1);
        self.update_command_context(cx);
        self.persist_workspace_snapshot(cx);

        cx.notify();
        Ok(())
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
        }
        self.mark_active_project(cx);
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
        let has_token = tab.prs_panel.read(cx).github_token().is_some();
        CommandContext::from_parts(
            !proj.remotes().is_empty(),
            proj.has_changes(),
            proj.repo_state(),
            !proj.stashes().is_empty(),
            !proj.status().staged.is_empty(),
            has_token,
        )
        .with_multi_commit_selection(tab.graph.read(cx).selected_commit_count() > 1)
        .with_previous_branch(proj.previous_branch().is_some())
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
        self.overlays.command_palette.update(cx, |cp, _cx| {
            cp.set_context(ctx);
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
            self.tabs.remove(index);
            // The tab in front is the one at the same position, or the last.
            let next = self.active_tab.min(self.tabs.len().saturating_sub(1));
            self.set_active_tab(next, cx);
            self.save_workspace_state(cx);
            cx.notify();
        }
    }

    pub fn go_home(&mut self, cx: &mut Context<Self>) {
        // Mark clean exit before clearing workspace
        self.mark_clean_exit(cx);
        self.tabs.clear();
        self.active_tab = 0;
        self.save_layout(cx);
        self.clear_active_workspace_state(cx);
        cx.notify();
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

        self.tabs.clear();
        self.active_tab = 0;
        self.active_workspace_id = Some(snapshot.id.clone());
        self.apply_layout_settings(&snapshot.layout);

        let mut opened_any = false;
        for repo_path in snapshot.repos.iter().filter(|path| path.exists()) {
            match self.open_repo(repo_path.clone(), cx) {
                Ok(()) => opened_any = true,
                Err(error) => {
                    log::error!(
                        "Failed to restore repo '{}' from workspace '{}': {}",
                        repo_path.display(),
                        snapshot.name,
                        error
                    );
                }
            }
        }

        if !opened_any {
            self.go_home(cx);
            anyhow::bail!(
                "Workspace '{}' has no available repositories",
                snapshot.name
            );
        }

        self.active_tab = snapshot
            .active_repo_index
            .min(self.tabs.len().saturating_sub(1));
        self.mark_active_project(cx);

        self.refresh_all_tabs_prioritized(cx);

        self.set_status_message(
            Message::verbatim(format!("Opened workspace '{}'", snapshot.name)),
            cx,
        );
        self.persist_workspace_snapshot(cx);
        cx.notify();
        Ok(())
    }

    pub(super) fn restore_last_workspace(&mut self, cx: &mut Context<Self>) {
        let snapshot = cx
            .try_global::<rgitui_settings::SettingsState>()
            .and_then(|settings| settings.active_workspace().cloned());

        if let Some(snapshot) = snapshot {
            if let Err(error) = self.restore_workspace_snapshot(snapshot, cx) {
                self.show_toast(error.to_string(), ToastKind::Error, cx);
            }
        } else {
            self.show_toast("No saved workspace available.", ToastKind::Info, cx);
        }
    }

    pub(super) fn current_layout_settings(&self) -> LayoutSettings {
        LayoutSettings {
            sidebar_width: self.layout.sidebar_width,
            detail_panel_width: self.layout.detail_panel_width,
            diff_viewer_height: self.layout.diff_viewer_height,
            commit_input_height: self.layout.commit_input_height,
            graph_hidden: self.layout.graph_hidden,
        }
    }

    pub(super) fn apply_layout_settings(&mut self, layout: &LayoutSettings) {
        self.layout.sidebar_width = layout.sidebar_width;
        self.layout.detail_panel_width = layout.detail_panel_width;
        self.layout.diff_viewer_height = layout.diff_viewer_height;
        self.layout.commit_input_height = layout.commit_input_height.max(300.0);
        self.layout.graph_hidden = layout.graph_hidden;
    }

    pub(super) fn persist_workspace_snapshot(&mut self, cx: &mut Context<Self>) {
        let repos: Vec<std::path::PathBuf> = self
            .tabs
            .iter()
            .map(|t| t.project.read(cx).repo_path().to_path_buf())
            .collect();

        if cx.try_global::<rgitui_settings::SettingsState>().is_none() {
            return;
        }

        let settings = cx.global_mut::<rgitui_settings::SettingsState>();
        for repo in &repos {
            settings.add_recent_repo(repo.clone());
        }

        if let Some(workspace_id) = settings.save_workspace_snapshot(
            self.active_workspace_id.as_deref(),
            repos,
            self.active_tab,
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
        self.status_message = None;
        self.operations.active_git_operation = None;
        self.operations.last_failed_git_operation = None;
        self.operations.active_operations.clear();
        self.operations.last_operation_output = None;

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
