//! Switching, naming and arranging workspaces: the home screen, the
//! workspace switcher, the workspace dialog, and which panels are shown.

use std::path::PathBuf;

use gpui::{Context, Entity};
use rgitui_git::GitProject;
use rgitui_i18n::{msg, t};
use rgitui_settings::SettingsState;

use crate::{
    ToastKind, WorkspaceDialogEvent, WorkspaceHome, WorkspaceHomeEvent, WorkspaceSwitcher,
    WorkspaceSwitcherEvent,
};

use super::tabs::UnavailableRepo;
use super::{PanelVisibility, ProjectTab, Workspace};

/// How many workspaces stay open after switching away from them, so that
/// switching back is instant. Their repositories stop refreshing while they
/// wait.
const PARKED_WORKSPACES: usize = 2;

/// A workspace switched away from, with its tabs still open.
pub(crate) struct ParkedWorkspace {
    pub tabs: Vec<ProjectTab>,
    pub active_tab: usize,
    pub unavailable_repos: Vec<UnavailableRepo>,
}

/// Puts `value` at the front of `parked` under `id`, replacing an entry with
/// the same id, and returns what falls off the end past `capacity`.
pub(crate) fn park_lru<T>(
    parked: &mut Vec<(String, T)>,
    id: String,
    value: T,
    capacity: usize,
) -> Vec<T> {
    parked.retain(|(parked_id, _)| parked_id != &id);
    parked.insert(0, (id, value));
    if parked.len() > capacity {
        parked
            .split_off(capacity)
            .into_iter()
            .map(|(_, value)| value)
            .collect()
    } else {
        Vec::new()
    }
}

/// Takes the entry for `id` out of `parked`.
pub(crate) fn unpark_lru<T>(parked: &mut Vec<(String, T)>, id: &str) -> Option<T> {
    let index = parked.iter().position(|(parked_id, _)| parked_id == id)?;
    Some(parked.remove(index).1)
}

/// The panels shown after focus mode is toggled from `current`, and what to
/// restore when it is toggled again.
pub(crate) fn toggle_focus_mode(
    current: PanelVisibility,
    restore: Option<PanelVisibility>,
) -> (PanelVisibility, Option<PanelVisibility>) {
    match restore {
        Some(previous) => (previous, None),
        None => (PanelVisibility::FOCUSED, Some(current)),
    }
}

impl Workspace {
    // ── Home ──────────────────────────────────────────────────────────

    /// Shows the home screen over whatever is open.
    pub(super) fn show_home(&mut self, cx: &mut Context<Self>) {
        self.home_visible = true;
        self.overlays
            .workspace_switcher
            .update(cx, |s, cx| s.dismiss(cx));
        let can_dismiss = !self.tabs.is_empty();
        self.home.update(cx, |home, cx| home.open(can_dismiss, cx));
        cx.notify();
    }

    /// Goes back from the home screen to the open tabs, if there are any.
    pub(super) fn hide_home(&mut self, cx: &mut Context<Self>) {
        if self.home_visible && !self.tabs.is_empty() {
            self.home_visible = false;
            self.dismiss_covered_toasts(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_home(&mut self, cx: &mut Context<Self>) {
        if self.home_visible && !self.tabs.is_empty() {
            self.hide_home(cx);
        } else {
            self.show_home(cx);
        }
    }

    /// Whether the home screen is what the window shows.
    pub(super) fn home_shown(&self) -> bool {
        self.home_visible || self.tabs.is_empty()
    }

    pub(super) fn subscribe_home(home: &Entity<WorkspaceHome>, cx: &mut Context<Self>) {
        cx.subscribe(home, |this, _, event: &WorkspaceHomeEvent, cx| {
            this.handle_home_event(event.clone(), cx);
        })
        .detach();
    }

    fn handle_home_event(&mut self, event: WorkspaceHomeEvent, cx: &mut Context<Self>) {
        match event {
            WorkspaceHomeEvent::OpenRepo(path) => self.open_repo_from_ui(path, cx),
            WorkspaceHomeEvent::OpenWorkspace(id) => self.switch_workspace(&id, cx),
            WorkspaceHomeEvent::RenameWorkspace(id) => self.prompt_rename_workspace(&id, cx),
            WorkspaceHomeEvent::DuplicateWorkspace(id) => self.duplicate_workspace(&id, cx),
            WorkspaceHomeEvent::SetWorkspacePinned(id, pinned) => {
                self.update_settings(cx, |state| state.set_workspace_pinned(&id, pinned));
                self.reload_home(cx);
            }
            WorkspaceHomeEvent::DeleteWorkspace(id) => self.prompt_delete_workspace(&id, cx),
            WorkspaceHomeEvent::NewWorkspace => self.prompt_new_workspace(cx),
            WorkspaceHomeEvent::RemoveRecent(path) => {
                self.update_settings(cx, |state| state.remove_recent_repo(&path));
                self.reload_home(cx);
            }
            WorkspaceHomeEvent::RelocateRecent(old, new) => {
                let new = rgitui_git::normalize_repo_path(new);
                self.update_settings(cx, |state| state.replace_recent_repo(&old, new.clone()));
                self.home.update(cx, |home, _| home.forget_glance(&new));
                self.reload_home(cx);
            }
            WorkspaceHomeEvent::RevealRecent(path) => super::layout::open_file_explorer(&path),
            WorkspaceHomeEvent::InitRepository(path) => self.init_repository(path, cx),
            WorkspaceHomeEvent::CloneRepository => {
                self.dialogs
                    .repo_clone_dialog
                    .update(cx, |dialog, cx| dialog.show_visible(None, cx));
            }
            WorkspaceHomeEvent::TypePath { creating } => self
                .overlays
                .repo_opener
                .update(cx, |opener, cx| opener.ask_for_path(creating, cx)),
            WorkspaceHomeEvent::Dismissed => self.hide_home(cx),
        }
    }

    fn reload_home(&mut self, cx: &mut Context<Self>) {
        self.home.update(cx, |home, cx| home.reload(cx));
    }

    /// Opens `path` as a tab, from a click rather than at startup: reports a
    /// failure and leaves home for the repository on success.
    pub(super) fn open_repo_from_ui(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        match self.open_repo(path, cx) {
            Ok(()) => {
                self.refresh_active_tab(cx);
                self.home_visible = false;
            }
            Err(error) => {
                self.home.update(cx, |home, cx| home.set_opening(None, cx));
                self.show_toast(error.to_string(), ToastKind::Error, cx);
            }
        }
        cx.notify();
    }

    /// Creates a repository in `path` off the UI thread and opens it.
    pub(super) fn init_repository(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move { rgitui_git::init_repository(&path) })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(workdir) => {
                    this.home.update(cx, |home, _| home.forget_glance(&workdir));
                    this.open_repo_from_ui(workdir, cx);
                }
                Err(error) => this.show_toast(rgitui_git::error_text(&error), ToastKind::Error, cx),
            })
            .ok();
        })
        .detach();
    }

    fn update_settings<R>(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut SettingsState) -> R,
    ) -> Option<R> {
        if !cx.has_global::<SettingsState>() {
            return None;
        }
        let state = cx.global_mut::<SettingsState>();
        let result = change(state);
        if let Err(error) = state.save() {
            log::error!("Failed to save workspaces: {}", error);
        }
        Some(result)
    }

    // ── Switching ─────────────────────────────────────────────────────

    pub(super) fn subscribe_workspace_switcher(
        switcher: &Entity<WorkspaceSwitcher>,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe(
            switcher,
            |this, _, event: &WorkspaceSwitcherEvent, cx| match event {
                WorkspaceSwitcherEvent::OpenWorkspace(id) => this.switch_workspace(id, cx),
                WorkspaceSwitcherEvent::OpenRepo(path) => this.open_repo_from_ui(path.clone(), cx),
            },
        )
        .detach();
    }

    pub(super) fn toggle_workspace_switcher(&mut self, cx: &mut Context<Self>) {
        let active = self.active_workspace_id.clone();
        self.overlays
            .workspace_switcher
            .update(cx, |switcher, cx| switcher.toggle(active.as_deref(), cx));
    }

    /// Makes workspace `id` the one on screen.
    ///
    /// The tabs being left stay open, parked, for the next few switches, so
    /// coming back to them is instant; their repositories are told they are
    /// behind and stop refreshing until then.
    pub(super) fn switch_workspace(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.active_workspace_id.as_deref() == Some(id) && !self.tabs.is_empty() {
            self.hide_home(cx);
            return;
        }
        let Some(snapshot) = cx
            .try_global::<SettingsState>()
            .and_then(|state| state.workspace(id).cloned())
        else {
            self.show_toast(t!("workspace.switch.missing"), ToastKind::Error, cx);
            return;
        };

        self.park_current_workspace(cx);

        if let Some(parked) = unpark_lru(&mut self.parked_workspaces, id) {
            self.tabs = parked.tabs;
            self.active_tab = parked.active_tab.min(self.tabs.len().saturating_sub(1));
            self.unavailable_repos = parked.unavailable_repos;
            self.active_workspace_id = Some(snapshot.id.clone());
            self.apply_layout_settings(&snapshot.layout);
            self.sync_detail_split(cx);
            self.update_settings(cx, |state| state.activate_workspace(id));
            self.set_active_tab(self.active_tab, cx);
            self.home_visible = false;
            self.set_status_message(
                msg!("workspace.status.opened", name = snapshot.name.clone()),
                cx,
            );
        } else if snapshot.repos.is_empty() {
            // A workspace with nothing in it yet is its home screen.
            self.active_workspace_id = Some(snapshot.id.clone());
            self.apply_layout_settings(&snapshot.layout);
            self.update_settings(cx, |state| state.activate_workspace(id));
            self.show_home(cx);
        } else if let Err(error) = self.restore_workspace_snapshot(snapshot, cx) {
            self.show_toast(error.to_string(), ToastKind::Error, cx);
        }
        self.update_command_context(cx);
        cx.notify();
    }

    /// Moves the open tabs out of the window and keeps them for a quick
    /// switch back. Tabs that belong to no saved workspace are closed.
    fn park_current_workspace(&mut self, cx: &mut Context<Self>) {
        self.save_layout(cx);
        let tabs = std::mem::take(&mut self.tabs);
        let active_tab = std::mem::take(&mut self.active_tab);
        let unavailable_repos = std::mem::take(&mut self.unavailable_repos);
        for tab in &tabs {
            tab.project
                .update(cx, |project, _| project.set_active(false));
        }
        let Some(id) = self.active_workspace_id.take() else {
            self.release_tabs(tabs, cx);
            return;
        };
        if tabs.is_empty() {
            return;
        }
        let evicted = park_lru(
            &mut self.parked_workspaces,
            id,
            ParkedWorkspace {
                tabs,
                active_tab,
                unavailable_repos,
            },
            PARKED_WORKSPACES,
        );
        for workspace in evicted {
            self.release_tabs(workspace.tabs, cx);
        }
    }

    // ── Naming ────────────────────────────────────────────────────────

    pub(super) fn subscribe_workspace_dialog(
        dialog: &Entity<crate::WorkspaceDialog>,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe(
            dialog,
            |this, _, event: &WorkspaceDialogEvent, cx| match event {
                WorkspaceDialogEvent::Create(name) => this.create_workspace(name, cx),
                WorkspaceDialogEvent::Rename { id, name } => {
                    let renamed = this
                        .update_settings(cx, |state| state.rename_workspace(id, name))
                        .unwrap_or(false);
                    if renamed {
                        this.set_status_message(
                            msg!("workspace.status.renamed", name = name.clone()),
                            cx,
                        );
                    }
                    this.reload_home(cx);
                    cx.notify();
                }
                WorkspaceDialogEvent::Delete(id) => this.delete_workspace(id, cx),
            },
        )
        .detach();
    }

    /// The workspace a command without one named acts on: the open one.
    fn current_workspace(&self, cx: &Context<Self>) -> Option<(String, String)> {
        let id = self.active_workspace_id.as_deref()?;
        let workspace = cx.try_global::<SettingsState>()?.workspace(id)?;
        Some((workspace.id.clone(), workspace.name.clone()))
    }

    fn workspace_name(&self, id: &str, cx: &Context<Self>) -> Option<String> {
        cx.try_global::<SettingsState>()?
            .workspace(id)
            .map(|workspace| workspace.name.clone())
    }

    pub(super) fn prompt_new_workspace(&mut self, cx: &mut Context<Self>) {
        let suggested = t!("workspace.new.default_name").to_string();
        self.dialogs
            .workspace_dialog
            .update(cx, |dialog, cx| dialog.show_create(suggested, cx));
    }

    pub(super) fn prompt_rename_workspace(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(name) = self.workspace_name(id, cx) else {
            return;
        };
        let id = id.to_string();
        self.dialogs
            .workspace_dialog
            .update(cx, |dialog, cx| dialog.show_rename(id, name, cx));
    }

    pub(super) fn prompt_delete_workspace(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(name) = self.workspace_name(id, cx) else {
            return;
        };
        let id = id.to_string();
        self.dialogs
            .workspace_dialog
            .update(cx, |dialog, cx| dialog.show_delete(id, name, cx));
    }

    /// Runs a workspace command on the open workspace, or explains that
    /// there is none.
    pub(super) fn with_current_workspace(
        &mut self,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, String, &mut Context<Self>),
    ) {
        match self.current_workspace(cx) {
            Some((id, _)) => action(self, id, cx),
            None => self.show_toast(t!("workspace.none_open"), ToastKind::Info, cx),
        }
    }

    /// Starts an empty workspace called `name` and shows its home screen.
    fn create_workspace(&mut self, name: &str, cx: &mut Context<Self>) {
        self.park_current_workspace(cx);
        let layout = self.current_layout_settings();
        let id = self.update_settings(cx, |state| state.create_workspace(name, layout));
        self.active_workspace_id = id;
        self.set_status_message(
            msg!("workspace.status.created", name = name.to_string()),
            cx,
        );
        self.show_home(cx);
        self.update_command_context(cx);
    }

    pub(super) fn duplicate_workspace(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(name) = self.workspace_name(id, cx) else {
            return;
        };
        let copy_name = t!("workspace.duplicate.name", name = name).to_string();
        let copied = self.update_settings(cx, |state| state.duplicate_workspace(id, &copy_name));
        if copied.flatten().is_some() {
            self.set_status_message(msg!("workspace.status.duplicated", name = copy_name), cx);
        }
        self.reload_home(cx);
    }

    /// Forgets workspace `id`. Deleting the open one closes its tabs and goes
    /// home; its repositories stay in the recent list.
    fn delete_workspace(&mut self, id: &str, cx: &mut Context<Self>) {
        let name = self.workspace_name(id, cx).unwrap_or_default();
        if let Some(parked) = unpark_lru(&mut self.parked_workspaces, id) {
            self.release_tabs(parked.tabs, cx);
        }
        if self.active_workspace_id.as_deref() == Some(id) {
            self.active_workspace_id = None;
            self.unavailable_repos.clear();
            let closed = std::mem::take(&mut self.tabs);
            self.release_tabs(closed, cx);
            self.active_tab = 0;
        }
        self.update_settings(cx, |state| state.delete_workspace(id));
        self.set_status_message(msg!("workspace.status.deleted", name = name), cx);
        if self.tabs.is_empty() {
            self.show_home(cx);
        } else {
            self.reload_home(cx);
        }
        self.update_command_context(cx);
        cx.notify();
    }

    // ── Panels ────────────────────────────────────────────────────────

    /// Shows the panels `visibility` describes. A change made by hand ends
    /// focus mode: what it would restore no longer matches what is shown.
    pub(super) fn set_panel_visibility(
        &mut self,
        visibility: PanelVisibility,
        cx: &mut Context<Self>,
    ) {
        self.layout.focus_mode_restore = None;
        self.apply_panel_visibility(visibility, cx);
    }

    fn apply_panel_visibility(&mut self, visibility: PanelVisibility, cx: &mut Context<Self>) {
        if self.layout.visibility != visibility {
            self.layout.visibility = visibility;
            self.schedule_layout_save(cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        let visibility = PanelVisibility {
            sidebar_hidden: !self.layout.visibility.sidebar_hidden,
            ..self.layout.visibility
        };
        self.set_panel_visibility(visibility, cx);
    }

    pub(super) fn toggle_right_panel(&mut self, cx: &mut Context<Self>) {
        let visibility = PanelVisibility {
            right_panel_hidden: !self.layout.visibility.right_panel_hidden,
            ..self.layout.visibility
        };
        self.set_panel_visibility(visibility, cx);
    }

    /// Hides everything but the diff, or puts back exactly what focus mode
    /// hid.
    pub(super) fn toggle_focus_mode(&mut self, cx: &mut Context<Self>) {
        let (visibility, restore) =
            toggle_focus_mode(self.layout.visibility, self.layout.focus_mode_restore);
        self.layout.focus_mode_restore = restore;
        self.apply_panel_visibility(visibility, cx);
    }

    /// What Escape does when nothing inside the window took it: leave focus
    /// mode, or leave the home screen. Returns whether it did either.
    pub(super) fn escape_layout(&mut self, cx: &mut Context<Self>) -> bool {
        if self.layout.focus_mode_restore.is_some() {
            self.toggle_focus_mode(cx);
            return true;
        }
        if self.home_visible && !self.tabs.is_empty() {
            self.hide_home(cx);
            return true;
        }
        false
    }

    // ── Fetch time ────────────────────────────────────────────────────

    /// Records that `project` just fetched from its remote.
    pub(super) fn note_fetched(&mut self, project: &Entity<GitProject>) {
        self.last_fetched
            .insert(project.entity_id(), chrono::Utc::now().timestamp());
    }

    /// When `project` last fetched in this session, as a Unix timestamp.
    pub(super) fn last_fetched(&self, project: &Entity<GitProject>) -> Option<i64> {
        self.last_fetched.get(&project.entity_id()).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parking_keeps_the_most_recent_and_drops_the_rest() {
        let mut parked = Vec::new();
        assert!(park_lru(&mut parked, "a".into(), 1, 2).is_empty());
        assert!(park_lru(&mut parked, "b".into(), 2, 2).is_empty());
        assert_eq!(park_lru(&mut parked, "c".into(), 3, 2), vec![1]);
        assert_eq!(unpark_lru(&mut parked, "b"), Some(2));
        assert_eq!(unpark_lru(&mut parked, "b"), None);
        assert_eq!(unpark_lru(&mut parked, "c"), Some(3));
    }

    #[test]
    fn parking_a_workspace_again_replaces_its_old_tabs() {
        let mut parked = vec![("a".to_string(), 1)];
        assert!(park_lru(&mut parked, "a".into(), 9, 2).is_empty());
        assert_eq!(parked, vec![("a".to_string(), 9)]);
    }

    #[test]
    fn focus_mode_hides_everything_and_restores_exactly_what_was_there() {
        let before = PanelVisibility {
            sidebar_hidden: true,
            right_panel_hidden: false,
            graph_hidden: false,
        };
        let (focused, restore) = toggle_focus_mode(before, None);
        assert_eq!(focused, PanelVisibility::FOCUSED);
        assert_eq!(restore, Some(before));
        assert_eq!(toggle_focus_mode(focused, restore), (before, None));
    }
}
