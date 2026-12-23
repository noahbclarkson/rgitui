use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use gpui::{App, BorrowAppContext, Context, Entity, Window};
use rgitui_i18n::{msg, t, tp};

use crate::ref_picker::{
    local_branch_for, PickedRef, RefKind, RefPicker, RefPickerEvent, RefPickerMode, RefSource,
};
use crate::{CommandId, CommitPanelEvent, ConfirmAction, ToastKind};
use rgitui_diff::{CopyKind, SelectionStep};
use rgitui_git::{BranchInfo, FileChangeKind, GitProject, PullLocalChanges, WorkingTreeStatus};
use rgitui_graph::GraphViewEvent;

use super::{
    BottomPanelMode, FocusedPanel, ProjectTab, RightPanelMode, ViewCacheEntry, ViewCacheKey,
    ViewCaches, Workspace,
};

/// Pixels the detail panel grows or shrinks by per keystroke.
const DETAIL_PANEL_STEP: f32 = 20.0;
/// Pixels the diff viewer grows or shrinks by per keystroke.
const DIFF_VIEWER_STEP: f32 = 30.0;

/// Which branch holds every commit of `branch`, and otherwise which one was
/// checked and does not: the current branch or the trunk.
fn branch_merge_status(
    branch: Option<&BranchInfo>,
    head: Option<&str>,
    trunk: Option<&str>,
) -> (Option<String>, Option<String>) {
    let Some(branch) = branch else {
        return (None, None);
    };
    let checks = [
        (branch.is_merged_into_head, head),
        (branch.is_merged_into_main, trunk),
    ];
    let first = |merged: bool| {
        checks
            .iter()
            .find(|(answer, into)| {
                *answer == Some(merged) && into.is_some_and(|into| into != branch.name)
            })
            .and_then(|(_, into)| into.map(String::from))
    };
    match first(true) {
        Some(into) => (Some(into), None),
        None => (None, first(false)),
    }
}

/// How many tracked and untracked files `status` lists. A file with staged and
/// unstaged changes is one file.
fn count_changed_files(status: &WorkingTreeStatus) -> (usize, usize) {
    let mut tracked: HashSet<&Path> = status.staged.iter().map(|f| f.path.as_path()).collect();
    let mut untracked = 0;
    for file in &status.unstaged {
        if file.kind == FileChangeKind::Untracked {
            untracked += 1;
        } else {
            tracked.insert(&file.path);
        }
    }
    (tracked.len(), untracked)
}

impl Workspace {
    /// Entry point for keyboard-invoked commands.
    ///
    /// The generated `on_action` handlers (see [`crate::keymap::attach_actions`])
    /// all land here. Commands that need a [`Window`] — to move focus or to
    /// focus an overlay's input — are handled directly; everything else goes to
    /// [`Self::execute_command`], which is also what the command palette calls.
    pub(super) fn dispatch_command(
        &mut self,
        cmd: CommandId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            CommandId::CommandPalette => {
                self.overlays.command_palette.update(cx, |palette, cx| {
                    palette.toggle(window, cx);
                });
            }
            CommandId::Settings => self.open_or_focus_settings(cx),
            CommandId::OpenRepo => {
                self.overlays.repo_opener.update(cx, |opener, cx| {
                    opener.toggle(window, cx);
                });
            }
            CommandId::Shortcuts => {
                self.overlays.shortcuts_help.update(cx, |help, cx| {
                    help.toggle(window, cx);
                });
            }
            CommandId::FocusSidebar => self.focus_panel(FocusedPanel::Sidebar, window, cx),
            // Asking for the graph by name is asking to see it.
            CommandId::FocusGraph => {
                self.set_graph_hidden(false, cx);
                self.focus_panel(FocusedPanel::Graph, window, cx);
            }
            CommandId::FocusDetailPanel => self.focus_panel(FocusedPanel::DetailPanel, window, cx),
            CommandId::FocusDiffViewer => self.focus_panel(FocusedPanel::DiffViewer, window, cx),
            CommandId::FocusNextPanel => self.focus_next_panel(window, cx),
            CommandId::FocusPrevPanel => self.focus_prev_panel(window, cx),
            CommandId::Search => self.toggle_graph_search(window, cx),
            CommandId::GlobalSearch => self.toggle_global_search(window, cx),
            cmd => self.execute_command(cmd, cx),
        }
    }

    /// Runs a `graph::*` command against the active tab's commit graph.
    ///
    /// `GraphView` lives in `rgitui_graph`, which cannot depend on this crate and
    /// therefore cannot name the actions. The workspace root is an ancestor of
    /// the graph on every dispatch path, so handling them here still means the
    /// bindings only fire while the graph holds focus — that is what the
    /// `GraphView` key context on its root element is for.
    pub(super) fn dispatch_graph_command(
        &mut self,
        cmd: CommandId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(graph) = self.tabs.get(self.active_tab).map(|tab| tab.graph.clone()) else {
            cx.propagate();
            return;
        };
        // Squashing needs the project, the rebase dialog and the toast queue, so it
        // is handled on the workspace rather than inside `graph.update`.
        if cmd == CommandId::SquashSelected {
            self.squash_selected_commits(cx);
            return;
        }
        graph.update(cx, |graph, cx| match cmd {
            CommandId::GraphSelectNext => graph.select_next_row(cx),
            CommandId::GraphSelectPrev => graph.select_prev_row(cx),
            CommandId::GraphSelectFirst => graph.select_first_row(cx),
            CommandId::GraphSelectLast => graph.select_last_row(cx),
            CommandId::GraphExtendSelectionNext => graph.extend_selection_next(cx),
            CommandId::GraphExtendSelectionPrev => graph.extend_selection_prev(cx),
            CommandId::GraphCancel => graph.cancel(window, cx),
            CommandId::CopyCommitSha => graph.copy_selected_sha(cx),
            CommandId::CopyCommitMessage => graph.copy_selected_message(cx),
            _ => cx.propagate(),
        });
    }

    /// Opens the interactive rebase dialog for the commits after `target`, or
    /// for the current branch's own commits when there is no target. The range
    /// is HEAD's first-parent line (see [`crate::squash::plan_rebase`]); a
    /// selection that cannot be rebased is explained in a toast instead.
    ///
    /// Both routes end here: the command (palette or keybinding) and the
    /// graph's context menu and drag-to-rebase grip.
    pub(super) fn open_interactive_rebase(
        &mut self,
        target: Option<git2::Oid>,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self
            .tabs
            .get(self.active_tab)
            .map(|tab| tab.project.clone())
        else {
            return;
        };
        let planned = {
            let proj = project.read(cx);
            proj.head_oid_at(proj.repo_path()).map(|head_oid| {
                crate::squash::plan_rebase(
                    proj.recent_commits(),
                    head_oid,
                    proj.head_branch(),
                    target,
                )
            })
        };
        match planned {
            Some(Ok(plan)) => {
                let branch = project.read(cx).head_branch().map(str::to_string);
                self.overlays.interactive_rebase.update(cx, |ir, cx| {
                    ir.show_visible(plan.entries, branch, plan.base_label, cx);
                });
            }
            Some(Err(rejection)) => {
                self.show_toast(rejection.message(), ToastKind::Warning, cx);
            }
            None => {
                self.show_toast(
                    crate::squash::RebaseRejection::HeadNotLoaded.message(),
                    ToastKind::Warning,
                    cx,
                );
            }
        }
    }

    /// Pre-fills the interactive rebase dialog with a plan that squashes the
    /// commits selected in the graph into the oldest of them.
    ///
    /// Nothing is executed here: the plan goes into the dialog so the user can
    /// review it, adjust the actions and confirm through the dialog's own
    /// `Execute` path. Validation happens first — see [`crate::squash`] for why —
    /// and a rejection becomes a toast that names the condition that failed.
    ///
    /// Both routes to squashing end here: the `graph::SquashSelected` keystroke
    /// and the graph's "Squash selected commits" context-menu item, which only
    /// checks that two rows are selected before emitting.
    pub(super) fn squash_selected_commits(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let graph = tab.graph.clone();
        let project = tab.project.clone();
        let selected = graph.read(cx).selected_commit_oids();

        let planned = {
            let proj = project.read(cx);
            proj.head_oid_at(proj.repo_path()).map(|head_oid| {
                crate::squash::plan_squash(proj.recent_commits(), head_oid, &selected)
            })
        };

        match planned {
            Some(Ok(plan)) => {
                let branch = project.read(cx).head_branch().map(str::to_string);
                self.overlays.interactive_rebase.update(cx, |ir, cx| {
                    ir.show_visible(plan.entries, branch, plan.base_label, cx);
                });
            }
            Some(Err(rejection)) => {
                self.show_toast(rejection.message(), ToastKind::Warning, cx);
            }
            None => {
                self.show_toast(t!("workspace.squash.no_head"), ToastKind::Warning, cx);
            }
        }
    }

    /// Runs a `diff::*` command against the active tab's diff viewer.
    ///
    /// Handled here for the same reason as [`Self::dispatch_graph_command`]:
    /// `rgitui_diff` sits below this crate and cannot name the actions.
    pub(super) fn dispatch_diff_command(
        &mut self,
        cmd: CommandId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            CommandId::DiffShowBlame => return self.execute_command(CommandId::Blame, cx),
            CommandId::DiffShowHistory => {
                return self.execute_command(CommandId::FileHistory, cx);
            }
            _ => {}
        }
        let Some(diff) = self
            .tabs
            .get(self.active_tab)
            .map(|tab| tab.diff_viewer.clone())
        else {
            cx.propagate();
            return;
        };
        diff.update(cx, |diff, cx| match cmd {
            CommandId::DiffSelectNext => diff.select_next_row(cx),
            CommandId::DiffSelectPrev => diff.select_prev_row(cx),
            CommandId::DiffSelectFirst => diff.select_first_row(cx),
            CommandId::DiffSelectLast => diff.select_last_row(cx),
            CommandId::NextHunk => diff.select_next_hunk(cx),
            CommandId::PrevHunk => diff.select_prev_hunk(cx),
            CommandId::ToggleDiffDisplayMode => diff.toggle_display_mode(cx),
            CommandId::DiffToggleFileView => diff.toggle_file_view(cx),
            CommandId::DiffTogglePreview => diff.toggle_rendered(cx),
            CommandId::DiffToggleImageZoom => diff.toggle_image_zoom(cx),
            CommandId::TogglePartialSelection => diff.toggle_partial_mode(cx),
            CommandId::StageSelection => diff.stage_selection(cx),
            CommandId::UnstageSelection => diff.unstage_selection(cx),
            CommandId::DiscardSelection => diff.discard_selection(cx),
            CommandId::StageCurrentHunk => diff.stage_current_hunk(cx),
            CommandId::UnstageCurrentHunk => diff.unstage_current_hunk(cx),
            CommandId::ApplySelection => diff.apply_selection(cx),
            CommandId::RevertSelection => diff.revert_selection(cx),
            CommandId::ApplyFile => diff.apply_file(cx),
            CommandId::RevertFile => diff.revert_file(cx),
            CommandId::CopyDiffSelection => diff.copy_selection(cx),
            CommandId::SelectAllDiffLines => diff.select_all_lines(cx),
            CommandId::DiffClearSelection => {
                // Nothing selected: Escape goes on to leave focus mode or home.
                if !diff.clear_selection(cx) {
                    cx.propagate();
                }
            }
            CommandId::DiffExtendSelectionLeft => {
                diff.extend_text_selection(SelectionStep::Left, cx)
            }
            CommandId::DiffExtendSelectionRight => {
                diff.extend_text_selection(SelectionStep::Right, cx)
            }
            CommandId::DiffExtendSelectionUp => diff.extend_text_selection(SelectionStep::Up, cx),
            CommandId::DiffExtendSelectionDown => {
                diff.extend_text_selection(SelectionStep::Down, cx)
            }
            CommandId::DiffExtendSelectionWordLeft => {
                diff.extend_text_selection(SelectionStep::WordLeft, cx)
            }
            CommandId::DiffExtendSelectionWordRight => {
                diff.extend_text_selection(SelectionStep::WordRight, cx)
            }
            CommandId::CopyDiffAsPatch => diff.copy_as(CopyKind::Patch, cx),
            CommandId::CopyDiffNewLines => diff.copy_as(CopyKind::NewLines, cx),
            CommandId::CopyDiffOldLines => diff.copy_as(CopyKind::OldLines, cx),
            CommandId::CopyDiffWithLineNumbers => diff.copy_as(CopyKind::WithLineNumbers, cx),
            CommandId::DiffViewOptions => diff.toggle_view_menu(cx),
            CommandId::DiffToggleWrap => diff.toggle_wrap(cx),
            CommandId::DiffToggleWhitespace => diff.toggle_whitespace(cx),
            CommandId::ConflictUseCurrent => diff.use_current_for_conflict(cx),
            CommandId::ConflictUseIncoming => diff.use_incoming_for_conflict(cx),
            CommandId::ConflictUseBoth => diff.use_both_for_conflict(false, cx),
            CommandId::ConflictUseBothReverse => diff.use_both_for_conflict(true, cx),
            CommandId::ConflictReset => diff.reset_conflict_choice(cx),
            CommandId::ConflictSave => diff.save_conflict_result(cx),
            CommandId::ConflictOpenEditor => diff.open_conflict_in_editor(cx),
            _ => cx.propagate(),
        });
    }

    /// Toggles the commit graph's search field, focusing it when it opens.
    ///
    /// Searching a hidden graph would filter rows nobody can see, so the graph
    /// is brought back first, with its search opened rather than toggled: one
    /// left open when the graph was hidden is not what the user is closing.
    fn toggle_graph_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let graph = tab.graph.clone();
        let revealing = self.layout.visibility.graph_hidden;
        self.set_graph_hidden(false, cx);
        graph.update(cx, |graph, cx| {
            if revealing {
                graph.open_search_focused(window, cx);
            } else {
                graph.toggle_search_focused(window, cx);
            }
        });
    }

    /// Widens (positive `delta`) or narrows the right-hand detail panel.
    fn resize_detail_panel(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.layout.detail_panel_width =
            self.clamp_detail_panel_width(self.layout.detail_panel_width + delta);
        self.schedule_layout_save(cx);
        cx.notify();
    }

    /// Heightens (positive `delta`) or shortens the bottom diff viewer.
    ///
    /// Steps from the height on screen rather than the stored one, which can
    /// be taller than a window that has since shrunk has room for.
    fn resize_diff_viewer(&mut self, delta: f32, cx: &mut Context<Self>) {
        let current = self.fit_diff_viewer_height(self.layout.diff_viewer_height);
        self.layout.diff_viewer_height = self.fit_diff_viewer_height(current + delta);
        self.schedule_layout_save(cx);
        cx.notify();
    }

    /// Hides or shows the commit graph, saving the choice with the rest of the
    /// layout.
    ///
    /// Focus left on a graph being hidden is moved on by the next render (see
    /// `Render for Workspace`): that is the one place every caller, the command
    /// palette included, reaches with a `Window`.
    pub(super) fn set_graph_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        if self.layout.visibility.graph_hidden == hidden {
            return;
        }
        let visibility = super::PanelVisibility {
            graph_hidden: hidden,
            ..self.layout.visibility
        };
        self.set_panel_visibility(visibility, cx);
    }

    /// Shows or hides the per-file line counts in every tab's Staged and
    /// Unstaged lists, and remembers the choice.
    ///
    /// Counts are only gathered while they are shown, so turning them on
    /// refreshes each open repository to fill them in.
    pub(super) fn set_change_line_stats(&mut self, enabled: bool, cx: &mut Context<Self>) {
        cx.update_global::<rgitui_settings::SettingsState, _>(|state, _| {
            state.settings_mut().show_change_line_stats = enabled;
            if let Err(error) = state.save() {
                log::warn!("Failed to save the line count setting: {}", error);
            }
        });
        for tab in &self.tabs {
            if enabled {
                tab.project
                    .update(cx, |project, cx| project.refresh(cx).detach());
            }
            tab.sidebar.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Checks out the branch the checkout in view was on before, like
    /// `git switch -`.
    pub(super) fn switch_to_previous_branch(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let project = tab.project.clone();
        let worktree_path = self.effective_worktree_path(cx);
        if tab.inspecting_worktree.is_none() {
            let branch = project.read(cx).previous_branch().map(str::to_owned);
            self.switch_back(&project, branch, &worktree_path, cx);
            return;
        }
        // The project caches the previous branch of its own checkout only.
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let path = worktree_path.clone();
            let branch = cx
                .background_executor()
                .spawn(async move { rgitui_git::previous_branch_in(&path) })
                .await;
            this.update(cx, |this, cx| {
                this.switch_back(&project, branch, &worktree_path, cx)
            })
            .ok();
        })
        .detach();
    }

    fn switch_back(
        &mut self,
        project: &Entity<GitProject>,
        branch: Option<String>,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) {
        let Some(branch) = branch else {
            self.show_toast(t!("workspace.previous_branch.none"), ToastKind::Info, cx);
            return;
        };
        project.update(cx, |proj, cx| {
            proj.checkout_branch_at(&branch, worktree_path, cx).detach()
        });
    }

    /// Shows the commit graph with HEAD's commit selected, scrolled into view and
    /// focused.
    pub(super) fn reveal_head(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_graph_hidden(false, cx);
        if let Some(tab) = self.tabs.get(self.active_tab) {
            if let Some(head) = tab.project.read(cx).head_oid() {
                tab.graph
                    .update(cx, |graph, cx| graph.reveal_head(head, cx));
            }
        }
        self.focus_panel(FocusedPanel::Graph, window, cx);
    }

    /// Swaps the bottom panel between the diff viewer and the working-tree search.
    fn toggle_global_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        if tab.bottom_panel_mode == BottomPanelMode::GlobalSearch {
            tab.global_search_view
                .update(cx, |search, cx| search.hide(cx));
            tab.bottom_panel_mode = BottomPanelMode::Diff;
        } else {
            tab.bottom_panel_mode = BottomPanelMode::GlobalSearch;
            tab.global_search_view.update(cx, |search, cx| {
                search.show(window, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn execute_command(&mut self, cmd: CommandId, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Settings => {
                self.open_or_focus_settings(cx);
            }
            CommandId::CreateBranch => {
                let taken = self.local_branch_names(cx);
                self.dialogs.branch_dialog.update(cx, |bd, cx| {
                    bd.show_visible(None, taken, cx);
                });
            }
            CommandId::OpenRepo => {
                self.overlays.repo_opener.update(cx, |ro, cx| {
                    ro.toggle_visible(cx);
                });
            }
            CommandId::Shortcuts => {
                self.overlays.shortcuts_help.update(cx, |sh, cx| {
                    sh.toggle_visible(cx);
                });
            }
            CommandId::OpenKeymap => {
                self.open_keymap_file(cx);
            }
            CommandId::WorkspaceHome => self.toggle_home(cx),
            CommandId::Quit => crate::app::quit(cx),
            CommandId::RestoreLastWorkspace => {
                self.restore_last_workspace(cx);
            }
            CommandId::Undo => {
                self.execute_undo(cx);
            }
            CommandId::PushAll => {
                let count = self.tabs.len();
                if count == 0 {
                    return;
                }
                self.show_toast(
                    tp!("workspace.push_all.started", count),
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
            CommandId::PullAll => {
                let count = self.tabs.len();
                if count == 0 {
                    return;
                }
                self.show_toast(
                    tp!("workspace.pull_all.started", count),
                    ToastKind::Info,
                    cx,
                );
                let local_changes = Self::pull_local_changes_setting(cx);
                for tab in &self.tabs {
                    let worktree_path = tab.effective_repo_path(cx);
                    tab.project.update(cx, |proj, cx| {
                        proj.pull_default_at(local_changes, &worktree_path, cx)
                            .detach();
                    });
                }
            }
            CommandId::OpenThemeEditor => {
                self.overlays.theme_editor.update(cx, |te, cx| {
                    te.show_for_active_theme(cx);
                });
            }
            CommandId::NextTab => {
                if !self.tabs.is_empty() {
                    self.set_active_tab((self.active_tab + 1) % self.tabs.len(), cx);
                }
            }
            CommandId::PrevTab => {
                if !self.tabs.is_empty() {
                    let previous = if self.active_tab == 0 {
                        self.tabs.len() - 1
                    } else {
                        self.active_tab - 1
                    };
                    self.set_active_tab(previous, cx);
                }
            }
            CommandId::CloseTab => {
                if !self.tabs.is_empty() {
                    self.close_tab(self.active_tab, cx);
                }
            }
            CommandId::ShrinkDetailPanel => self.resize_detail_panel(-DETAIL_PANEL_STEP, cx),
            CommandId::GrowDetailPanel => self.resize_detail_panel(DETAIL_PANEL_STEP, cx),
            CommandId::ShrinkDiffViewer => self.resize_diff_viewer(-DIFF_VIEWER_STEP, cx),
            CommandId::GrowDiffViewer => self.resize_diff_viewer(DIFF_VIEWER_STEP, cx),
            CommandId::ToggleGraph => {
                self.set_graph_hidden(!self.layout.visibility.graph_hidden, cx)
            }
            CommandId::ToggleSidebar => self.toggle_sidebar(cx),
            CommandId::ToggleRightPanel => self.toggle_right_panel(cx),
            CommandId::ToggleFocusMode => self.toggle_focus_mode(cx),
            CommandId::SwitchWorkspace => self.toggle_workspace_switcher(cx),
            CommandId::NewWorkspace => self.prompt_new_workspace(cx),
            CommandId::RenameWorkspace => {
                self.with_current_workspace(cx, |this, id, cx| {
                    this.prompt_rename_workspace(&id, cx)
                });
            }
            CommandId::DeleteWorkspace => {
                self.with_current_workspace(cx, |this, id, cx| {
                    this.prompt_delete_workspace(&id, cx)
                });
            }
            CommandId::DuplicateWorkspace => {
                self.with_current_workspace(cx, |this, id, cx| this.duplicate_workspace(&id, cx));
            }
            // Toggling the palette needs a `Window`, so it is handled in
            // `dispatch_command`. It is `[hidden]`, so the palette never
            // dispatches it to itself. The panel-focus commands likewise need a
            // `Window` and are `[hidden]`.
            CommandId::CommandPalette
            | CommandId::FocusSidebar
            | CommandId::FocusGraph
            | CommandId::FocusDetailPanel
            | CommandId::FocusDiffViewer
            | CommandId::FocusNextPanel
            | CommandId::FocusPrevPanel => {}
            cmd => {
                let Some(tab) = self.tabs.get(self.active_tab).cloned() else {
                    return;
                };
                self.execute_tab_command(cmd, &tab, cx);
            }
        }
    }

    pub(super) fn execute_tab_command(
        &mut self,
        cmd: CommandId,
        tab: &ProjectTab,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            CommandId::Fetch => {
                let worktree_path = tab.effective_repo_path(cx);
                tab.project.update(cx, |proj, cx| {
                    proj.fetch_default_at(&worktree_path, cx).detach();
                });
            }
            // From the palette, which holds focus while it is open, so the
            // diff viewer's own bindings cannot take these.
            CommandId::CopyDiffAsPatch
            | CommandId::CopyDiffNewLines
            | CommandId::CopyDiffOldLines
            | CommandId::CopyDiffWithLineNumbers => {
                let kind = match cmd {
                    CommandId::CopyDiffAsPatch => CopyKind::Patch,
                    CommandId::CopyDiffNewLines => CopyKind::NewLines,
                    CommandId::CopyDiffOldLines => CopyKind::OldLines,
                    _ => CopyKind::WithLineNumbers,
                };
                tab.diff_viewer
                    .update(cx, |diff, cx| diff.copy_as(kind, cx));
            }
            CommandId::DiffViewOptions => {
                if let Some(active) = self.tabs.get_mut(self.active_tab) {
                    active.bottom_panel_mode = BottomPanelMode::Diff;
                }
                tab.diff_viewer
                    .update(cx, |diff, cx| diff.toggle_view_menu(cx));
            }
            CommandId::DiffToggleWrap => {
                tab.diff_viewer.update(cx, |diff, cx| diff.toggle_wrap(cx));
            }
            CommandId::DiffToggleWhitespace => {
                tab.diff_viewer
                    .update(cx, |diff, cx| diff.toggle_whitespace(cx));
            }
            CommandId::Pull => {
                let local_changes = Self::pull_local_changes_setting(cx);
                let worktree_path = tab.effective_repo_path(cx);
                tab.project.update(cx, |proj, cx| {
                    proj.pull_default_at(local_changes, &worktree_path, cx)
                        .detach();
                });
            }
            CommandId::PullAutostash => {
                let worktree_path = tab.effective_repo_path(cx);
                tab.project.update(cx, |proj, cx| {
                    proj.pull_default_at(PullLocalChanges::Autostash, &worktree_path, cx)
                        .detach();
                });
            }
            CommandId::Push => {
                let worktree_path = tab.effective_repo_path(cx);
                tab.project.update(cx, |proj, cx| {
                    proj.push_default_at(false, &worktree_path, cx).detach();
                });
            }
            // PushAll and PullAll are handled in execute_command (iterates all tabs).
            // Adding no-op arms here to satisfy exhaustiveness checker since
            // the cmd=> catchall can theoretically pass them to execute_tab_command.
            CommandId::PushAll | CommandId::PullAll => {}
            CommandId::Commit => {
                tab.commit_panel.update(cx, |cp, cx| {
                    cp.request_commit(cx);
                });
            }
            CommandId::StageAll => {
                let worktree_path = tab.effective_repo_path(cx);
                tab.project.update(cx, |proj, cx| {
                    proj.stage_all_at(&worktree_path, cx).detach();
                });
            }
            CommandId::UnstageAll => {
                let worktree_path = tab.effective_repo_path(cx);
                tab.project.update(cx, |proj, cx| {
                    proj.unstage_all_at(&worktree_path, cx).detach();
                });
            }
            CommandId::StashSave => {
                self.dialogs.stash_save_dialog.update(cx, |d, cx| {
                    d.show_visible(cx);
                });
            }
            CommandId::StashPop => {
                self.pop_latest_stash(cx);
            }
            CommandId::ToggleDiffMode => {
                tab.diff_viewer.update(cx, |dv, cx| {
                    dv.toggle_display_mode(cx);
                });
            }
            CommandId::ToggleFileView => {
                tab.diff_viewer.update(cx, |dv, cx| {
                    dv.toggle_file_view(cx);
                });
            }
            CommandId::TogglePreview => {
                tab.diff_viewer.update(cx, |dv, cx| {
                    dv.toggle_rendered(cx);
                });
            }
            CommandId::AiMessage => {
                // Emitting the panel's own event routes through the same
                // guarded handler the button uses, so the keyboard cannot
                // start a request the button would have refused.
                tab.commit_panel.update(cx, |_cp, cx| {
                    cx.emit(CommitPanelEvent::GenerateAiMessage);
                });
            }
            CommandId::MergeBranch => self.open_ref_picker(RefPickerMode::Merge, cx),
            CommandId::Refresh => {
                tab.project.update(cx, |proj, cx| {
                    proj.refresh(cx).detach();
                });
            }
            CommandId::Search => {
                // As in `toggle_graph_search`: a hidden graph comes back with
                // its search open, never closed.
                let revealing = self.layout.visibility.graph_hidden;
                self.set_graph_hidden(false, cx);
                if !(revealing && tab.graph.read(cx).is_search_visible()) {
                    tab.graph.update(cx, |g, cx| {
                        g.toggle_search(cx);
                    });
                }
            }
            // The graph's cursor, when it is on a commit, is the base: the
            // commits after it are rewritten, as `git rebase -i <commit>` does.
            CommandId::InteractiveRebase => {
                let target = tab
                    .graph
                    .read(cx)
                    .selected_commit()
                    .map(|commit| commit.oid);
                self.open_interactive_rebase(target, cx);
            }
            CommandId::StashDrop => {
                let latest = tab.project.read(cx).stashes().first();
                if let Some(action) = latest.map(ConfirmAction::drop_stash) {
                    self.dialogs.confirm_dialog.update(cx, |cd, cx| {
                        cd.show_visible(action, cx);
                    });
                } else {
                    self.show_toast(t!("workspace.stash.none_to_drop"), ToastKind::Warning, cx);
                }
            }
            CommandId::StashApply => {
                let latest = tab.project.read(cx).stashes().first().map(|s| s.oid);
                if let Some(oid) = latest {
                    let worktree_path = tab.effective_repo_path(cx);
                    tab.project.update(cx, |proj, cx| {
                        proj.stash_apply_at(oid, &worktree_path, cx).detach();
                    });
                } else {
                    self.show_toast(t!("workspace.stash.none_to_apply"), ToastKind::Warning, cx);
                }
            }
            CommandId::ForcePush => {
                self.confirm_force_push(cx);
            }
            CommandId::DiscardAll => {
                let (tracked, _) = self.changed_file_counts(cx);
                if tracked == 0 {
                    self.show_toast(t!("git.error.nothing_to_discard"), ToastKind::Info, cx);
                    return;
                }
                self.dialogs.confirm_dialog.update(cx, |cd, cx| {
                    cd.show_visible(ConfirmAction::DiscardAll { files: tracked }, cx);
                });
            }
            CommandId::CleanUntracked => {
                let (_, untracked) = self.changed_file_counts(cx);
                if untracked == 0 {
                    self.show_toast(t!("palette.unavailable.untracked"), ToastKind::Info, cx);
                    return;
                }
                self.dialogs.confirm_dialog.update(cx, |cd, cx| {
                    cd.show_visible(ConfirmAction::CleanUntracked { files: untracked }, cx);
                });
            }
            CommandId::AbortOperation => {
                let worktree_path = self.effective_worktree_path(cx);
                let state = tab.project.read(cx).repo_state_at(&worktree_path);
                if state.is_clean() {
                    self.show_toast(
                        t!("palette.unavailable.in_progress"),
                        ToastKind::Warning,
                        cx,
                    );
                } else {
                    self.dialogs.confirm_dialog.update(cx, |cd, cx| {
                        cd.show_visible(ConfirmAction::AbortOperation(state), cx);
                    });
                }
            }
            CommandId::ContinueMerge => {
                let worktree_path = self.effective_worktree_path(cx);
                let state = tab.project.read(cx).repo_state_at(&worktree_path);
                if state.is_clean() {
                    self.show_toast(
                        t!("palette.unavailable.in_progress"),
                        ToastKind::Warning,
                        cx,
                    );
                } else if state.continue_subcommand().is_none() {
                    // Bisect is the only in-progress state git cannot continue:
                    // it advances by judging the checked-out commit instead.
                    self.show_toast(
                        t!(
                            "workspace.continue.no_step",
                            operation = state.label().translated()
                        ),
                        ToastKind::Warning,
                        cx,
                    );
                } else if tab.project.read(cx).has_conflicts_at(&worktree_path) {
                    self.show_toast(t!("workspace.continue.conflicts"), ToastKind::Error, cx);
                } else {
                    tab.project.update(cx, |proj, cx| {
                        proj.continue_operation_at(&worktree_path, cx).detach();
                    });
                }
            }
            CommandId::CreateTag => {
                let worktree_path = self.effective_worktree_path(cx);
                if let Some(oid) = tab.project.read(cx).head_oid_at(&worktree_path) {
                    self.open_tag_dialog(oid, cx);
                } else {
                    self.show_toast(t!("workspace.tag.no_head"), ToastKind::Error, cx);
                }
            }
            CommandId::CreateWorktree => {
                let worktree_path = self.effective_worktree_path(cx);
                let branch = tab.project.read(cx).head_branch_at(&worktree_path);
                self.dialogs.worktree_dialog.update(cx, |wd, cx| {
                    wd.show_visible(branch, cx);
                });
            }
            CommandId::CreatePr => {
                self.open_create_pr_dialog(cx);
            }
            CommandId::ResetHard => {
                self.dialogs.confirm_dialog.update(cx, |cd, cx| {
                    cd.show_visible(ConfirmAction::ResetHard("HEAD".to_string()), cx);
                });
            }
            CommandId::RenameBranch => {
                let worktree_path = self.effective_worktree_path(cx);
                if let Some(name) = tab.project.read(cx).head_branch_at(&worktree_path) {
                    let taken = self.local_branch_names(cx);
                    self.dialogs.rename_dialog.update(cx, |rd, cx| {
                        rd.show_visible(name, taken, cx);
                    });
                } else {
                    self.show_toast(t!("workspace.rename.detached"), ToastKind::Error, cx);
                }
            }
            CommandId::CherryPick | CommandId::RevertCommit => {
                self.act_on_selected_commit(cmd, tab, cx);
            }
            CommandId::DeleteBranch => self.open_ref_picker(RefPickerMode::Delete, cx),
            CommandId::SwitchBranch => self.open_ref_picker(RefPickerMode::Switch, cx),
            CommandId::SwitchToPreviousBranch => self.switch_to_previous_branch(cx),
            CommandId::Blame => {
                self.toggle_blame_view(tab, cx);
            }
            CommandId::FileHistory => {
                self.toggle_file_history_view(tab, cx);
            }
            CommandId::Reflog => {
                self.toggle_reflog_view(tab, cx);
            }
            CommandId::WorktreesOverview => self.toggle_worktrees_overview(cx),
            CommandId::ReviewChanges => self.review_checkout_in_view(cx),
            CommandId::PruneWorktrees => self.prune_worktrees(cx),
            CommandId::Bisect => {
                self.toggle_bisect_view(tab, cx);
            }
            CommandId::Submodules => {
                self.toggle_submodule_view(tab, cx);
            }
            CommandId::GlobalSearch => {
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    if tab.bottom_panel_mode == BottomPanelMode::GlobalSearch {
                        tab.global_search_view
                            .update(cx, |search, cx| search.hide(cx));
                        tab.bottom_panel_mode = BottomPanelMode::Diff;
                    } else {
                        tab.bottom_panel_mode = BottomPanelMode::GlobalSearch;
                        tab.global_search_view
                            .update(cx, |search, cx| search.show_without_focus(cx));
                    }
                    cx.notify();
                }
            }
            CommandId::BisectStart => {
                let state = tab.project.read(cx).repo_state();
                if matches!(state, rgitui_git::RepoState::Bisect) {
                    self.show_toast(t!("workspace.bisect.already"), ToastKind::Warning, cx);
                } else {
                    tab.project.update(cx, |proj, cx| {
                        proj.bisect_start(cx).detach();
                    });
                }
            }
            CommandId::BisectGood => {
                let state = tab.project.read(cx).repo_state();
                if !matches!(state, rgitui_git::RepoState::Bisect) {
                    self.show_toast(t!("workspace.bisect.none"), ToastKind::Warning, cx);
                } else {
                    tab.project.update(cx, |proj, cx| {
                        proj.bisect_good(None, cx).detach();
                    });
                }
            }
            CommandId::BisectBad => {
                let state = tab.project.read(cx).repo_state();
                if !matches!(state, rgitui_git::RepoState::Bisect) {
                    self.show_toast(t!("workspace.bisect.none"), ToastKind::Warning, cx);
                } else {
                    tab.project.update(cx, |proj, cx| {
                        proj.bisect_bad(None, cx).detach();
                    });
                }
            }
            CommandId::BisectReset => {
                let state = tab.project.read(cx).repo_state();
                if !matches!(state, rgitui_git::RepoState::Bisect) {
                    self.show_toast(t!("workspace.bisect.none"), ToastKind::Warning, cx);
                } else {
                    tab.project.update(cx, |proj, cx| {
                        proj.bisect_reset(cx).detach();
                    });
                }
            }
            CommandId::BisectSkip => {
                let state = tab.project.read(cx).repo_state();
                if !matches!(state, rgitui_git::RepoState::Bisect) {
                    self.show_toast(t!("workspace.bisect.none"), ToastKind::Warning, cx);
                } else {
                    tab.project.update(cx, |proj, cx| {
                        proj.bisect_skip(None, cx).detach();
                    });
                }
            }
            CommandId::ToggleIssues => {
                if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
                    if active_tab.right_panel_mode == RightPanelMode::Issues {
                        active_tab.right_panel_mode = RightPanelMode::Details;
                    } else {
                        active_tab.right_panel_mode = RightPanelMode::Issues;
                    }
                    cx.notify();
                }
            }
            CommandId::TogglePullRequests => {
                if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
                    if active_tab.right_panel_mode == RightPanelMode::PullRequests {
                        active_tab.right_panel_mode = RightPanelMode::Details;
                    } else {
                        active_tab.right_panel_mode = RightPanelMode::PullRequests;
                    }
                    cx.notify();
                }
            }
            CommandId::ToggleBranchHealth => {
                if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
                    if active_tab.right_panel_mode == RightPanelMode::BranchHealth {
                        active_tab.right_panel_mode = RightPanelMode::Details;
                    } else {
                        active_tab.right_panel_mode = RightPanelMode::BranchHealth;
                        let bh = active_tab.branch_health_panel.clone();
                        bh.update(cx, |panel, cx| {
                            panel.refresh(cx);
                        });
                    }
                    cx.notify();
                }
            }
            CommandId::ToggleStashes => {
                if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
                    if active_tab.right_panel_mode == RightPanelMode::Stashes {
                        active_tab.right_panel_mode = RightPanelMode::Details;
                    } else {
                        active_tab.right_panel_mode = RightPanelMode::Stashes;
                        let sp = active_tab.stashes_panel.clone();
                        sp.update(cx, |panel, cx| {
                            panel.refresh(cx);
                        });
                    }
                    cx.notify();
                }
            }
            CommandId::StashBranch => {
                self.show_toast(t!("workspace.stash_branch.hint"), ToastKind::Info, cx);
            }
            CommandId::Settings
            | CommandId::CreateBranch
            | CommandId::OpenRepo
            | CommandId::Shortcuts
            | CommandId::OpenKeymap
            | CommandId::WorkspaceHome
            | CommandId::Quit
            | CommandId::RestoreLastWorkspace
            | CommandId::Undo
            | CommandId::OpenThemeEditor
            | CommandId::CommandPalette
            | CommandId::NextTab
            | CommandId::PrevTab
            | CommandId::CloseTab
            | CommandId::FocusSidebar
            | CommandId::FocusGraph
            | CommandId::FocusDetailPanel
            | CommandId::FocusDiffViewer
            | CommandId::FocusNextPanel
            | CommandId::FocusPrevPanel
            | CommandId::ShrinkDetailPanel
            | CommandId::GrowDetailPanel
            | CommandId::ShrinkDiffViewer
            | CommandId::GrowDiffViewer
            | CommandId::ToggleGraph
            | CommandId::ToggleSidebar
            | CommandId::ToggleRightPanel
            | CommandId::ToggleFocusMode
            | CommandId::SwitchWorkspace
            | CommandId::NewWorkspace
            | CommandId::RenameWorkspace
            | CommandId::DeleteWorkspace
            | CommandId::DuplicateWorkspace => {}
            // View-owned commands. Each is handled by the panel, overlay or
            // dialog whose key context scopes it — the shared `menu` commands on
            // whichever element holds the selection, the `graph` and `diff` ones
            // on the workspace root (see `dispatch_view_command`) because those
            // two views live in crates that cannot name these actions. They are
            // listed rather than swept up by a wildcard so that adding a command
            // forces a decision about where it is handled.
            CommandId::Cancel
            | CommandId::Confirm
            | CommandId::SelectNext
            | CommandId::SelectPrev
            | CommandId::SelectFirst
            | CommandId::SelectLast
            | CommandId::GraphSelectNext
            | CommandId::GraphSelectPrev
            | CommandId::GraphSelectFirst
            | CommandId::GraphSelectLast
            | CommandId::GraphExtendSelectionNext
            | CommandId::GraphExtendSelectionPrev
            | CommandId::SquashSelected
            | CommandId::GraphCancel
            | CommandId::CopyCommitSha
            | CommandId::CopyCommitMessage
            | CommandId::DiffSelectNext
            | CommandId::DiffSelectPrev
            | CommandId::DiffSelectFirst
            | CommandId::DiffSelectLast
            | CommandId::NextHunk
            | CommandId::PrevHunk
            | CommandId::ToggleDiffDisplayMode
            | CommandId::DiffToggleFileView
            | CommandId::DiffTogglePreview
            | CommandId::DiffToggleImageZoom
            | CommandId::DiffShowBlame
            | CommandId::DiffShowHistory
            | CommandId::TogglePartialSelection
            | CommandId::StageSelection
            | CommandId::UnstageSelection
            | CommandId::DiscardSelection
            | CommandId::StageCurrentHunk
            | CommandId::UnstageCurrentHunk
            | CommandId::ApplySelection
            | CommandId::RevertSelection
            | CommandId::ApplyFile
            | CommandId::RevertFile
            | CommandId::CopyDiffSelection
            | CommandId::SelectAllDiffLines
            | CommandId::DiffClearSelection
            | CommandId::DiffExtendSelectionLeft
            | CommandId::DiffExtendSelectionRight
            | CommandId::DiffExtendSelectionUp
            | CommandId::DiffExtendSelectionDown
            | CommandId::DiffExtendSelectionWordLeft
            | CommandId::DiffExtendSelectionWordRight
            | CommandId::ConflictUseCurrent
            | CommandId::ConflictUseIncoming
            | CommandId::ConflictUseBoth
            | CommandId::ConflictUseBothReverse
            | CommandId::ConflictReset
            | CommandId::ConflictSave
            | CommandId::ConflictOpenEditor
            | CommandId::ToggleFileTree
            | CommandId::PrevCommitDetails
            | CommandId::NextCommitDetails
            | CommandId::FileSearch
            | CommandId::ToggleStageRow
            | CommandId::DiscardRow
            | CommandId::FilterBranches
            | CommandId::BlameShowDiff
            | CommandId::BlameShowHistory
            | CommandId::HistoryShowDiff
            | CommandId::HistoryShowBlame
            | CommandId::ReflogCopySha
            | CommandId::ReflogCheckout
            | CommandId::ReflogResetSoft
            | CommandId::ReflogResetHard
            | CommandId::RebaseMoveUp
            | CommandId::RebaseMoveDown
            | CommandId::RebasePick
            | CommandId::RebaseReword
            | CommandId::RebaseSquash
            | CommandId::RebaseFixup
            | CommandId::RebaseDrop
            | CommandId::ThemeEditorNextField
            | CommandId::ThemeEditorPrevField
            | CommandId::SubmitPullRequest
            | CommandId::CopyText
            | CommandId::SelectAllText => {}
        }
    }

    fn toggle_blame_view(&mut self, tab: &ProjectTab, cx: &mut Context<Self>) {
        if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
            if active_tab.bottom_panel_mode == BottomPanelMode::Blame {
                active_tab.bottom_panel_mode = BottomPanelMode::Diff;
                cx.notify();
                return;
            }
        }

        let Some(cache_key) = tab.current_view_cache_key(cx) else {
            self.show_toast(t!("workspace.blame.no_file"), ToastKind::Info, cx);
            return;
        };

        // Check cache first — instant switch if available.
        if let Ok(mut cache) = tab.caches.blame.lock() {
            if let Some(ViewCacheEntry::Ready(lines)) = cache.get(&cache_key) {
                let display_path = cache_key.file_path.clone();
                tab.blame_view.update(cx, |bv, cx| {
                    bv.set_blame(lines, display_path, cx);
                });
                if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
                    active_tab.bottom_panel_mode = BottomPanelMode::Blame;
                }
                cx.notify();
                return;
            }
        }

        let entry = tab
            .caches
            .blame
            .lock()
            .ok()
            .and_then(|mut cache| cache.get(&cache_key));
        match entry {
            Some(ViewCacheEntry::Loading) => {
                self.show_toast(t!("workspace.blame.loading"), ToastKind::Info, cx)
            }
            Some(ViewCacheEntry::Unavailable(reason)) => {
                log::debug!("Blame unavailable for {}: {}", cache_key.file_path, reason);
                self.show_toast(t!("workspace.blame.unavailable"), ToastKind::Info, cx);
            }
            Some(ViewCacheEntry::Ready(_)) => {}
            None => {
                Self::prefetch_blame_and_history(cache_key, tab.caches.clone(), cx);
                self.show_toast(t!("workspace.blame.preparing"), ToastKind::Info, cx);
            }
        }
    }

    fn toggle_file_history_view(&mut self, tab: &ProjectTab, cx: &mut Context<Self>) {
        if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
            if active_tab.bottom_panel_mode == BottomPanelMode::FileHistory {
                active_tab.bottom_panel_mode = BottomPanelMode::Diff;
                cx.notify();
                return;
            }
        }

        let Some(cache_key) = tab.current_view_cache_key(cx) else {
            self.show_toast(t!("workspace.history.no_file"), ToastKind::Info, cx);
            return;
        };

        // Check cache first.
        if let Ok(mut cache) = tab.caches.history.lock() {
            if let Some(ViewCacheEntry::Ready(commits)) = cache.get(&cache_key) {
                let display_path = cache_key.file_path.clone();
                tab.file_history_view.update(cx, |fv, cx| {
                    fv.set_history(commits, display_path, cx);
                });
                if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
                    active_tab.bottom_panel_mode = BottomPanelMode::FileHistory;
                }
                cx.notify();
                return;
            }
        }

        let entry = tab
            .caches
            .history
            .lock()
            .ok()
            .and_then(|mut cache| cache.get(&cache_key));
        match entry {
            Some(ViewCacheEntry::Loading) => {
                self.show_toast(t!("workspace.history.loading"), ToastKind::Info, cx)
            }
            Some(ViewCacheEntry::Unavailable(reason)) => {
                log::debug!(
                    "History unavailable for {}: {}",
                    cache_key.file_path,
                    reason
                );
                self.show_toast(t!("workspace.history.unavailable"), ToastKind::Info, cx);
            }
            Some(ViewCacheEntry::Ready(_)) => {}
            None => {
                Self::prefetch_blame_and_history(cache_key, tab.caches.clone(), cx);
                self.show_toast(t!("workspace.history.preparing"), ToastKind::Info, cx);
            }
        }
    }

    fn toggle_reflog_view(&mut self, tab: &ProjectTab, cx: &mut Context<Self>) {
        if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
            if active_tab.bottom_panel_mode == BottomPanelMode::Reflog {
                active_tab.bottom_panel_mode = BottomPanelMode::Diff;
                cx.notify();
                return;
            }
        }

        self.load_reflog(tab.project.clone(), cx);
    }

    /// Shows HEAD's reflog of the checkout in view in `project`'s tab.
    pub(super) fn load_reflog(&mut self, project: Entity<GitProject>, cx: &mut Context<Self>) {
        let checkout = |workspace: &Self, cx: &gpui::App| {
            let tab = workspace.tabs.iter().find(|tab| tab.project == project)?;
            Some(match &tab.inspecting_worktree {
                Some(inspecting) => inspecting.path.clone(),
                None => tab.project.read(cx).repo_path().to_path_buf(),
            })
        };
        let Some(worktree_path) = checkout(self, cx) else {
            return;
        };
        let task = project.update(cx, |proj, cx| {
            proj.reflog_async_at("HEAD".to_string(), &worktree_path, cx)
        });
        let project = project.clone();

        cx.spawn(
            async move |this, cx: &mut gpui::AsyncApp| match task.await {
                Ok(entries) => {
                    cx.update(|cx| {
                        let _ = this.update(cx, |workspace, cx| {
                            let Some(tab) =
                                workspace.tabs.iter_mut().find(|tab| tab.project == project)
                            else {
                                return;
                            };
                            // Another checkout came into view meanwhile, and
                            // asked for its own.
                            let in_view = match &tab.inspecting_worktree {
                                Some(inspecting) => inspecting.path == worktree_path,
                                None => project.read(cx).repo_path() == worktree_path,
                            };
                            if !in_view {
                                return;
                            }
                            tab.bottom_panel_mode = BottomPanelMode::Reflog;
                            tab.reflog_view
                                .update(cx, |view, cx| view.set_entries(entries, cx));
                            cx.notify();
                        });
                    });
                }
                Err(e) => {
                    cx.update(|cx| {
                        let _ = this.update(cx, |workspace, cx| {
                            workspace.show_toast(
                                t!("workspace.reflog.failed", error = e),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    });
                }
            },
        )
        .detach();
    }

    fn toggle_submodule_view(&mut self, tab: &ProjectTab, cx: &mut Context<Self>) {
        if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
            if active_tab.bottom_panel_mode == BottomPanelMode::Submodules {
                active_tab.bottom_panel_mode = BottomPanelMode::Diff;
                cx.notify();
                return;
            }
        }

        let project = tab.project.clone();
        let submodule_view = tab.submodule_view.clone();
        let active_tab_index = self.active_tab;

        let task = project.update(cx, |proj, cx| proj.submodules_async(cx));

        cx.spawn(
            async move |this, cx: &mut gpui::AsyncApp| match task.await {
                Ok(submodules) => {
                    cx.update(|cx| {
                        submodule_view.update(cx, |sv, cx| {
                            sv.set_submodules(submodules, cx);
                        });
                        let _ = this.update(cx, |workspace, cx| {
                            if let Some(active_tab) = workspace.tabs.get_mut(active_tab_index) {
                                active_tab.bottom_panel_mode = BottomPanelMode::Submodules;
                            }
                            cx.notify();
                        });
                    });
                }
                Err(e) => {
                    cx.update(|cx| {
                        let _ = this.update(cx, |workspace, cx| {
                            workspace.show_toast(
                                t!("workspace.submodules.failed", error = e),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    });
                }
            },
        )
        .detach();
    }

    fn toggle_bisect_view(&mut self, tab: &ProjectTab, cx: &mut Context<Self>) {
        if let Some(active_tab) = self.tabs.get_mut(self.active_tab) {
            if active_tab.bottom_panel_mode == BottomPanelMode::Bisect {
                active_tab.bottom_panel_mode = BottomPanelMode::Diff;
                cx.notify();
                return;
            }
        }

        let project = tab.project.clone();
        let bisect_view = tab.bisect_view.clone();
        let active_tab_index = self.active_tab;

        let task = project.update(cx, |proj, cx| proj.bisect_log_async(cx));

        cx.spawn(
            async move |this, cx: &mut gpui::AsyncApp| match task.await {
                Ok(entries) => {
                    cx.update(|cx| {
                        bisect_view.update(cx, |bv, cx| {
                            bv.set_entries(entries, cx);
                        });
                        let _ = this.update(cx, |workspace, cx| {
                            if let Some(active_tab) = workspace.tabs.get_mut(active_tab_index) {
                                active_tab.bottom_panel_mode = BottomPanelMode::Bisect;
                            }
                            cx.notify();
                        });
                    });
                }
                Err(e) => {
                    cx.update(|cx| {
                        let _ = this.update(cx, |workspace, cx| {
                            workspace.show_toast(
                                t!("workspace.bisect.log_failed", error = e),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    });
                }
            },
        )
        .detach();
    }

    /// Bring an open Blame or History view up to date with the blame and
    /// history just computed for `key`.
    ///
    /// A refresh of the file on screen leaves those views open (see
    /// `diff_change_shows_diff` in `events.rs`); without this they would keep
    /// showing the file as it was before the edit. Only a view already showing
    /// `key`'s file, in the tab whose diff `key` describes, is touched.
    fn show_refreshed_file_views(&mut self, key: &ViewCacheKey, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            if tab.current_view_cache_key(cx).as_ref() != Some(key) {
                continue;
            }
            match tab.bottom_panel_mode {
                BottomPanelMode::Blame
                    if tab.blame_view.read(cx).file_path() == Some(key.file_path.as_str()) =>
                {
                    let entry = tab.caches.blame.lock().ok().and_then(|mut c| c.get(key));
                    if let Some(ViewCacheEntry::Ready(lines)) = entry {
                        let path = key.file_path.clone();
                        tab.blame_view
                            .update(cx, |view, cx| view.set_blame(lines, path, cx));
                    }
                }
                BottomPanelMode::FileHistory
                    if tab.file_history_view.read(cx).file_path()
                        == Some(key.file_path.as_str()) =>
                {
                    let entry = tab.caches.history.lock().ok().and_then(|mut c| c.get(key));
                    if let Some(ViewCacheEntry::Ready(commits)) = entry {
                        let path = key.file_path.clone();
                        tab.file_history_view
                            .update(cx, |view, cx| view.set_history(commits, path, cx));
                    }
                }
                _ => {}
            }
        }
    }

    /// Prefetch blame and file history for a file in the background.
    /// Called when a diff is opened so switching is near-instant.
    pub(super) fn prefetch_blame_and_history(
        cache_key: ViewCacheKey,
        caches: ViewCaches,
        cx: &mut Context<Self>,
    ) {
        let blame_cache = caches.blame.clone();
        let history_cache = caches.history.clone();
        let blame_path = std::path::PathBuf::from(&cache_key.file_path);
        let history_path = blame_path.clone();
        let repo1 = cache_key.repo_path.clone();
        let repo2 = cache_key.repo_path.clone();
        let commit_oid = cache_key
            .commit_id
            .as_deref()
            .and_then(|oid| git2::Oid::from_str(oid).ok());
        let invalid_commit = cache_key.commit_id.is_some() && commit_oid.is_none();
        let finished_key = cache_key.clone();

        // Reserve each missing entry before spawning. A click or a second
        // DiffChanged event now observes Loading instead of starting duplicate
        // Git commands.
        let run_blame = blame_cache
            .lock()
            .map(|mut cache| {
                if cache.contains(&cache_key) {
                    false
                } else {
                    cache.insert(cache_key.clone(), ViewCacheEntry::Loading);
                    true
                }
            })
            .unwrap_or(false);
        let run_history = history_cache
            .lock()
            .map(|mut cache| {
                if cache.contains(&cache_key) {
                    false
                } else {
                    cache.insert(cache_key.clone(), ViewCacheEntry::Loading);
                    true
                }
            })
            .unwrap_or(false);
        if !run_blame && !run_history {
            return;
        }

        cx.spawn(
            async move |this: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                // Run both in parallel on the background executor.
                let blame_key = cache_key.clone();
                let history_key = cache_key;

                let blame_fut = cx.background_executor().spawn({
                    let cache = blame_cache.clone();
                    async move {
                        if !run_blame {
                            return;
                        }
                        let entry = if invalid_commit {
                            ViewCacheEntry::Unavailable("Invalid commit identifier".to_string())
                        } else {
                            match rgitui_git::compute_blame(&repo1, &blame_path, commit_oid) {
                                Ok(lines) if !lines.is_empty() => ViewCacheEntry::Ready(lines),
                                Ok(_) => ViewCacheEntry::Unavailable(
                                    "The file has no blameable lines".to_string(),
                                ),
                                Err(error) => ViewCacheEntry::Unavailable(error.to_string()),
                            }
                        };
                        if let Ok(mut cache) = cache.lock() {
                            cache.insert(blame_key, entry);
                        }
                    }
                });

                let history_fut = cx.background_executor().spawn({
                    let cache = history_cache.clone();
                    async move {
                        if !run_history {
                            return;
                        }
                        let entry = if invalid_commit {
                            ViewCacheEntry::Unavailable("Invalid commit identifier".to_string())
                        } else {
                            match rgitui_git::compute_file_history_at(
                                &repo2,
                                &history_path,
                                50,
                                commit_oid,
                            ) {
                                Ok(commits) if !commits.is_empty() => {
                                    ViewCacheEntry::Ready(commits)
                                }
                                Ok(_) => ViewCacheEntry::Unavailable(
                                    "The file has no committed history".to_string(),
                                ),
                                Err(error) => ViewCacheEntry::Unavailable(error.to_string()),
                            }
                        };
                        if let Ok(mut cache) = cache.lock() {
                            cache.insert(history_key, entry);
                        }
                    }
                });

                blame_fut.await;
                history_fut.await;
                this.update(cx, |workspace, cx| {
                    workspace.show_refreshed_file_views(&finished_key, cx);
                    cx.notify();
                })
                .ok();
            },
        )
        .detach();
    }
}

/// Names a dialog must not reuse, read from the active repository so a clash
/// is reported in the dialog instead of by git after it closes.
impl Workspace {
    /// The active repository's local branch names.
    pub(crate) fn local_branch_names(&self, cx: &gpui::App) -> Vec<String> {
        self.tabs
            .get(self.active_tab)
            .map(|tab| {
                tab.project
                    .read(cx)
                    .branches()
                    .iter()
                    .filter(|branch| !branch.is_remote)
                    .map(|branch| branch.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The active repository's tag names.
    pub(crate) fn tag_names(&self, cx: &gpui::App) -> Vec<String> {
        self.tabs
            .get(self.active_tab)
            .map(|tab| {
                tab.project
                    .read(cx)
                    .tags()
                    .iter()
                    .map(|tag| tag.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Branches and their pull requests.
impl Workspace {
    pub(super) fn subscribe_prs_panel(panel: &Entity<crate::PrsPanel>, cx: &mut Context<Self>) {
        cx.subscribe(panel, |this, panel, event: &crate::PrsPanelEvent, cx| {
            if let crate::PrsPanelEvent::BranchPullRequestsChanged = event {
                let active = this
                    .tabs
                    .get(this.active_tab)
                    .is_some_and(|tab| tab.prs_panel == panel);
                if active {
                    super::events::update_toolbar_for_active_worktree(this, cx);
                }
                // The branch rows show each open pull request's number.
                if let Some(sidebar) = this
                    .tabs
                    .iter()
                    .find(|tab| tab.prs_panel == panel)
                    .map(|tab| tab.sidebar.clone())
                {
                    let numbers = panel
                        .read(cx)
                        .branch_pull_requests()
                        .iter()
                        .map(|(branch, pr)| (branch.clone(), pr.number))
                        .collect();
                    sidebar.update(cx, |sidebar, cx| sidebar.set_pull_requests(numbers, cx));
                }
            }
        })
        .detach();
    }

    /// Each branch of the active repository that has an open pull request,
    /// keyed by branch name.
    ///
    /// Read from the pull requests already loaded or stored, never by asking
    /// GitHub, so it is empty until the pull request list has been loaded
    /// once. A change arrives as [`crate::PrsPanelEvent::BranchPullRequestsChanged`]
    /// from the tab's PR panel.
    pub fn branch_pull_requests(
        &self,
        cx: &gpui::App,
    ) -> Arc<HashMap<String, crate::BranchPullRequest>> {
        self.tabs
            .get(self.active_tab)
            .map(|tab| tab.prs_panel.read(cx).branch_pull_requests())
            .unwrap_or_default()
    }

    /// The open pull request of the branch checked out where the user is
    /// looking: the inspected worktree's, or the repository's.
    pub(super) fn active_branch_pull_request(
        &self,
        cx: &gpui::App,
    ) -> Option<crate::BranchPullRequest> {
        let tab = self.tabs.get(self.active_tab)?;
        let project = tab.project.read(cx);
        let branch = match &tab.inspecting_worktree {
            Some(inspecting) => project
                .worktree_at(&inspecting.path)
                .and_then(|worktree| worktree.branch.clone()),
            None => project.head_branch().map(String::from),
        }?;
        tab.prs_panel
            .read(cx)
            .pull_request_for_branch(&branch)
            .cloned()
    }

    /// Shows pull request `number` in the active tab's pull request panel,
    /// bringing the right column back if it was hidden.
    pub(super) fn show_pull_request(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.layout.visibility.right_panel_hidden {
            self.toggle_right_panel(cx);
        }
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        tab.right_panel_mode = RightPanelMode::PullRequests;
        let panel = tab.prs_panel.clone();
        panel.update(cx, |panel, cx| panel.open_pull_request(number, cx));
        cx.notify();
    }
}

/// The commands that act on one ref or one commit.
impl Workspace {
    pub(super) fn subscribe_ref_picker(picker: &Entity<RefPicker>, cx: &mut Context<Self>) {
        cx.subscribe(picker, |this, _, event: &RefPickerEvent, cx| match event {
            RefPickerEvent::Picked { mode, picked } => this.run_picked_ref(*mode, picked, cx),
        })
        .detach();
    }

    /// Opens the tag dialog for `oid`, naming the commit where it is loaded.
    pub(super) fn open_tag_dialog(&mut self, oid: git2::Oid, cx: &mut Context<Self>) {
        let summary = self.tabs.get(self.active_tab).and_then(|tab| {
            tab.project
                .read(cx)
                .recent_commits()
                .iter()
                .find(|commit| commit.oid == oid)
                .map(|commit| commit.summary.clone())
        });
        let taken = self.tag_names(cx);
        self.dialogs.tag_dialog.update(cx, |dialog, cx| {
            dialog.show_visible(oid, summary, taken, cx);
        });
    }

    /// Opens the ref picker on the active repository's branches and tags, for
    /// the checkout in view.
    pub(super) fn open_ref_picker(&mut self, mode: RefPickerMode, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let project = tab.project.read(cx);
        let branches = project.branches().to_vec();
        let tags = project.tags().to_vec();
        let head = project.head_branch_at(&self.effective_worktree_path(cx));
        let worktree = tab
            .inspecting_worktree
            .as_ref()
            .map(|worktree| worktree.name.clone());
        let tag_oids: HashSet<git2::Oid> = tags.iter().map(|tag| tag.oid).collect();
        let tag_times: HashMap<git2::Oid, i64> = project
            .recent_commits()
            .iter()
            .filter(|commit| tag_oids.contains(&commit.oid))
            .map(|commit| (commit.oid, commit.time.timestamp()))
            .collect();
        let tag_time = |oid: git2::Oid| tag_times.get(&oid).copied();
        let source = RefSource {
            branches: &branches,
            tags: &tags,
            head: head.as_deref(),
            worktree: worktree.as_deref(),
            tag_time: &tag_time,
        };
        self.overlays
            .ref_picker
            .update(cx, |picker, cx| picker.show(mode, &source, cx));
    }

    /// Does what the ref picker was opened for with the ref it returned.
    fn run_picked_ref(&mut self, mode: RefPickerMode, picked: &PickedRef, cx: &mut Context<Self>) {
        let Some(project) = self
            .tabs
            .get(self.active_tab)
            .map(|tab| tab.project.clone())
        else {
            return;
        };
        let worktree_path = self.effective_worktree_path(cx);
        match mode {
            RefPickerMode::Switch if picked.kind == RefKind::Tag => {
                project.update(cx, |proj, cx| {
                    proj.checkout_tag_at(&picked.name, &worktree_path, cx)
                        .detach()
                });
            }
            RefPickerMode::Switch => {
                // A remote branch with a local branch tracking it already is
                // a switch to that branch, not a second one.
                let target = local_branch_for(picked, project.read(cx).branches())
                    .unwrap_or(picked.name.as_str())
                    .to_owned();
                project.update(cx, |proj, cx| {
                    proj.checkout_branch_at(&target, &worktree_path, cx)
                        .detach()
                });
            }
            RefPickerMode::Merge => {
                project.update(cx, |proj, cx| {
                    proj.merge_branch_at(&picked.name, &worktree_path, cx)
                        .detach()
                });
            }
            RefPickerMode::Delete => self.confirm_branch_delete(picked.name.clone(), cx),
        }
    }

    /// Asks to confirm deleting local branch `name`, saying which branch holds
    /// its commits, or warning when the current one does not.
    pub(super) fn confirm_branch_delete(&mut self, name: String, cx: &mut Context<Self>) {
        let (merged_into, unmerged_from) =
            self.tabs.get(self.active_tab).map_or((None, None), |tab| {
                let project = tab.project.read(cx);
                let head = project.branches().iter().find(|branch| branch.is_head);
                branch_merge_status(
                    project
                        .branches()
                        .iter()
                        .find(|branch| !branch.is_remote && branch.name == name),
                    head.map(|branch| branch.name.as_str()),
                    project.trunk_branch().map(|branch| branch.name.as_str()),
                )
            });
        let warning = unmerged_from.map(|into| {
            msg!(
                "confirm.warning.unmerged_branch",
                branch = &name,
                into = into
            )
        });
        self.dialogs.confirm_dialog.update(cx, |dialog, cx| {
            dialog.show_with_warning(
                ConfirmAction::BranchDelete { name, merged_into },
                warning,
                cx,
            );
        });
    }

    /// Pops the latest stash into the checkout in view.
    pub(super) fn pop_latest_stash(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.active_project().cloned() else {
            return;
        };
        let Some(oid) = project.read(cx).stashes().first().map(|stash| stash.oid) else {
            self.show_toast(t!("workspace.stash.none_to_apply"), ToastKind::Warning, cx);
            return;
        };
        let worktree_path = self.effective_worktree_path(cx);
        project.update(cx, |proj, cx| {
            proj.stash_pop_at(oid, &worktree_path, cx).detach();
        });
    }

    /// Asks to confirm a force push, naming the branch it overwrites when the
    /// current one tracks an upstream.
    fn confirm_force_push(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let project = tab.project.read(cx);
        let upstream = project
            .head_branch_at(&tab.effective_repo_path(cx))
            .and_then(|head| {
                project
                    .branches()
                    .iter()
                    .find(|branch| !branch.is_remote && branch.name == head)?
                    .upstream
                    .clone()
            });
        let (remote, branch) = upstream
            .and_then(|upstream| {
                // A remote's name can hold a slash too.
                project.remotes().iter().find_map(|remote| {
                    let branch = upstream.strip_prefix(&remote.name)?.strip_prefix('/')?;
                    Some((remote.name.clone(), branch.to_string()))
                })
            })
            .unzip();
        self.dialogs.confirm_dialog.update(cx, |dialog, cx| {
            dialog.show_visible(ConfirmAction::ForcePush { branch, remote }, cx);
        });
    }

    /// How many tracked and untracked files have changes in the checkout in
    /// view.
    pub(super) fn changed_file_counts(&self, cx: &App) -> (usize, usize) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return (0, 0);
        };
        let (status, _) = super::events::active_worktree_status(tab, tab.project.read(cx));
        count_changed_files(&status)
    }

    /// Cherry-picks or reverts the commit selected in the graph, through the
    /// handler the graph's own menu uses, so both record the same undo.
    fn act_on_selected_commit(&mut self, cmd: CommandId, tab: &ProjectTab, cx: &mut Context<Self>) {
        let Some(oid) = tab
            .graph
            .read(cx)
            .selected_commit()
            .map(|commit| commit.oid)
        else {
            let message = if cmd == CommandId::CherryPick {
                t!("workspace.cherry_pick.no_selection")
            } else {
                t!("workspace.revert.no_selection")
            };
            self.show_toast(message, ToastKind::Info, cx);
            return;
        };
        let event = if cmd == CommandId::CherryPick {
            GraphViewEvent::CherryPick(oid)
        } else {
            GraphViewEvent::RevertCommit(oid)
        };
        tab.graph.update(cx, |_, cx| cx.emit(event));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_git::FileStatus;

    fn file(path: &str, kind: FileChangeKind) -> FileStatus {
        FileStatus {
            path: path.into(),
            kind,
            old_path: None,
            additions: 0,
            deletions: 0,
        }
    }

    #[test]
    fn a_file_with_staged_and_unstaged_changes_is_counted_once() {
        let status = WorkingTreeStatus {
            staged: vec![file("a.rs", FileChangeKind::Modified)],
            unstaged: vec![
                file("a.rs", FileChangeKind::Modified),
                file("b.rs", FileChangeKind::Deleted),
                file("new.rs", FileChangeKind::Untracked),
            ],
            last_modified: None,
        };
        assert_eq!(count_changed_files(&status), (2, 1));
    }

    #[test]
    fn a_branch_is_merged_when_the_current_branch_or_the_trunk_holds_it() {
        let branch = |into_head, into_trunk| BranchInfo {
            name: "topic".into(),
            is_head: false,
            is_remote: false,
            upstream: None,
            ahead: None,
            behind: None,
            tip_oid: None,
            author_email: None,
            last_commit_time: None,
            is_merged_into_main: into_trunk,
            is_merged_into_head: into_head,
        };
        let status = |branch: &BranchInfo, head: Option<&str>| {
            branch_merge_status(Some(branch), head, Some("main"))
        };
        let dev = Some("dev");

        let merged = |into: &str| (Some(into.to_string()), None);
        assert_eq!(status(&branch(Some(true), None), dev), merged("dev"));
        assert_eq!(
            status(&branch(Some(false), Some(true)), dev),
            merged("main")
        );
        assert_eq!(
            status(&branch(Some(false), Some(false)), dev),
            (None, Some("dev".to_string()))
        );
        assert_eq!(status(&branch(None, None), dev), (None, None));
        // The branch checked out in the main checkout holds itself.
        assert_eq!(
            status(&branch(Some(true), None), Some("topic")),
            (None, None)
        );
    }
}
