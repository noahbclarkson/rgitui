use std::time::Instant;

use gpui::{Bounds, Entity, EntityId, FocusHandle, Pixels, WeakEntity, WeakFocusHandle};
use rgitui_git::{
    GitOperationKind, GitOperationState, GitOperationUpdate, GitProject, OperationFailure,
};

use crate::{
    BranchDialog, CommandPalette, CommitMessageDialog, CommitPanel, ConfirmDialog, CreatePrDialog,
    InteractiveRebase, RenameDialog, RepoCloneDialog, RepoOpener, ShortcutsHelp, StashBranchDialog,
    StashSaveDialog, TagDialog, ThemeEditorDialog, WorktreeDialog,
};

use super::focus::{DrawnPanels, OverlayFocus};
use super::{ActiveOperation, OperationOutput};

/// Which of the panels around the diff are hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct PanelVisibility {
    pub sidebar_hidden: bool,
    pub right_panel_hidden: bool,
    /// Whether the commit graph is hidden so the bottom panel fills the center
    /// column.
    pub graph_hidden: bool,
}

impl PanelVisibility {
    /// Everything but the diff hidden: what focus mode shows.
    pub const FOCUSED: Self = Self {
        sidebar_hidden: true,
        right_panel_hidden: true,
        graph_hidden: true,
    };
}

/// Layout dimensions for resizable panels.
pub(crate) struct LayoutState {
    pub sidebar_width: f32,
    pub detail_panel_width: f32,
    pub diff_viewer_height: f32,
    pub commit_input_height: f32,
    /// The panels hidden right now. Sizes are kept while a panel is hidden,
    /// so showing it again restores the split the user had.
    pub visibility: PanelVisibility,
    /// What focus mode replaced, while it is on; leaving it puts exactly this
    /// back.
    pub focus_mode_restore: Option<PanelVisibility>,
    /// The view the right column opens on for each new tab.
    pub right_panel_tab: rgitui_settings::RightPanelTab,
    /// The sidebar sections new tabs open with, by id; `None` for the defaults.
    pub sidebar_sections: Option<Vec<String>>,
    /// The height the commit details were dragged to above the changed-files
    /// list, shared by every tab; `None` for the automatic split.
    pub detail_metadata_height: Option<f32>,
    pub content_bounds: Bounds<Pixels>,
    pub right_panel_bounds: Bounds<Pixels>,
    /// Where the right column's tab strip is scrolled, when it is too narrow
    /// for every tab.
    pub right_tab_scroll: gpui::ScrollHandle,
    /// Where the strip of repository tabs is scrolled.
    pub project_tab_scroll: gpui::ScrollHandle,
}

impl LayoutState {
    /// The panel visibility a saved layout records: focus mode is a passing
    /// state, so what it hid is saved as it was before.
    pub fn persisted_visibility(&self) -> PanelVisibility {
        self.focus_mode_restore.unwrap_or(self.visibility)
    }

    /// Takes on a saved layout. Widths are only floored here; how much of the
    /// window a side panel may take is decided when it is drawn.
    pub fn apply(&mut self, layout: &rgitui_settings::LayoutSettings) {
        self.sidebar_width = layout.sidebar_width.max(super::MIN_SIDEBAR_WIDTH);
        self.detail_panel_width = layout
            .detail_panel_width
            .max(super::layout::MIN_DETAIL_PANEL_WIDTH);
        self.diff_viewer_height = layout.diff_viewer_height;
        self.commit_input_height = layout.commit_input_height.max(300.0);
        self.visibility = PanelVisibility {
            sidebar_hidden: layout.sidebar_hidden,
            right_panel_hidden: layout.right_panel_hidden,
            graph_hidden: layout.graph_hidden,
        };
        self.focus_mode_restore = None;
        self.right_panel_tab = layout.right_panel_tab;
        self.sidebar_sections = layout.sidebar_sections.clone();
        self.detail_metadata_height = layout.detail_metadata_height;
    }

    /// The layout as saved settings record it.
    pub fn to_settings(&self) -> rgitui_settings::LayoutSettings {
        let visibility = self.persisted_visibility();
        rgitui_settings::LayoutSettings {
            sidebar_width: self.sidebar_width,
            detail_panel_width: self.detail_panel_width,
            diff_viewer_height: self.diff_viewer_height,
            commit_input_height: self.commit_input_height,
            graph_hidden: visibility.graph_hidden,
            sidebar_hidden: visibility.sidebar_hidden,
            right_panel_hidden: visibility.right_panel_hidden,
            right_panel_tab: self.right_panel_tab,
            sidebar_sections: self.sidebar_sections.clone(),
            detail_metadata_height: self.detail_metadata_height,
        }
    }
}

/// Modal dialog entities.
pub(crate) struct DialogState {
    pub branch_dialog: Entity<BranchDialog>,
    pub tag_dialog: Entity<TagDialog>,
    pub commit_message_dialog: Entity<CommitMessageDialog>,
    pub rename_dialog: Entity<RenameDialog>,
    pub confirm_dialog: Entity<ConfirmDialog>,
    pub stash_save_dialog: Entity<StashSaveDialog>,
    pub worktree_dialog: Entity<WorktreeDialog>,
    pub stash_branch_dialog: Entity<StashBranchDialog>,
    pub create_pr_dialog: Entity<CreatePrDialog>,
    pub repo_clone_dialog: Entity<RepoCloneDialog>,
    pub workspace_dialog: Entity<crate::WorkspaceDialog>,
    /// The checkout the stash dialog was opened for: another tab may be in
    /// front by the time the dialog is done.
    pub stash_target: Option<(WeakEntity<GitProject>, std::path::PathBuf)>,
}

/// Overlay entities (command palette, settings, etc).
pub(crate) struct OverlayState {
    pub command_palette: Entity<CommandPalette>,
    pub interactive_rebase: Entity<InteractiveRebase>,
    pub repo_opener: Entity<RepoOpener>,
    pub shortcuts_help: Entity<ShortcutsHelp>,
    pub theme_editor: Entity<ThemeEditorDialog>,
    pub workspace_switcher: Entity<crate::WorkspaceSwitcher>,
    pub ref_picker: Entity<crate::ref_picker::RefPicker>,
    /// The repository whose tab was right-clicked, and where, while its menu
    /// is open.
    pub tab_menu: Option<(gpui::EntityId, gpui::Point<gpui::Pixels>)>,
}

/// The commit panel one AI generation belongs to, captured when the request is
/// dispatched.
///
/// The panel used to be looked up by comparing each tab's `effective_repo_path`
/// against the id's, which is mutable inspection state: entering or leaving a
/// worktree mid-generation made every subsequent event match no tab, so the
/// result was dropped and the originating panel spun forever.
pub(crate) struct AiGenerationTarget {
    pub sequence: u64,
    pub panel: WeakEntity<CommitPanel>,
}

/// Git operation tracking state.
pub(crate) struct OperationState {
    /// The repository of the operation that just succeeded and what its toast
    /// says, for the undo recorded right after it.
    pub last_success: Option<(std::path::PathBuf, rgitui_i18n::Message)>,
    /// An operation refused for its credentials whose banner sent the user
    /// to sign in, and the repository it ran in; it is retried there once an
    /// account for that host connects.
    pub auth_retry: Option<(WeakEntity<GitProject>, GitOperationUpdate)>,
    /// The panel the in-flight AI generation writes to. The generator refuses
    /// to start a second generation while one is running, so one slot is all
    /// there can ever be.
    pub ai_target: Option<AiGenerationTarget>,
    /// The parts of the diff on screen that were sent to be staged, unstaged
    /// or discarded, so pressing the same button twice asks once.
    pub partial_changes: Vec<rgitui_git::PartialChange>,
}

/// What the git operations of one tab's repository are doing, and how the last
/// one ended. It belongs to the tab: operation ids are only unique within a
/// repository, and a failure is shown over, and retried in, the repository it
/// happened in.
#[derive(Clone, Default)]
pub(crate) struct TabOperations {
    pub active_git_operation: Option<GitOperationUpdate>,
    pub last_failed_git_operation: Option<GitOperationUpdate>,
    pub active_operations: Vec<ActiveOperation>,
    /// What git printed for an operation that succeeded, while it is shown.
    pub last_operation_output: Option<OperationOutput>,
    /// Whether the last failure came in the middle of a merge, rebase or the
    /// like, so it no longer matters once that is over.
    pub failed_mid_operation: bool,
    /// Whether the failure banner shows all that git said.
    pub failure_details_open: bool,
    /// The toasts on screen for failures of this repository.
    pub failure_toasts: Vec<FailureToast>,
}

/// A toast that reports a failed operation, so it can go once it is out of
/// date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FailureToast {
    pub id: usize,
    pub kind: GitOperationKind,
    /// See [`TabOperations::failed_mid_operation`].
    pub mid_operation: bool,
    /// It stands in for a banner that shows once the repository is on screen.
    pub banner_waiting: bool,
}

impl TabOperations {
    /// Put away the last failure.
    pub fn clear_failure(&mut self) {
        self.last_failed_git_operation = None;
        self.failed_mid_operation = false;
        self.failure_details_open = false;
    }

    /// Take in a report from the repository's `GitProject`.
    pub fn note(&mut self, update: &GitOperationUpdate) {
        if update.state == GitOperationState::Running {
            self.active_git_operation = Some(update.clone());
            self.last_operation_output = None;
            self.active_operations.push(ActiveOperation {
                id: update.id,
                label: update.summary.clone(),
                started_at: Instant::now(),
            });
            return;
        }
        self.active_operations.retain(|op| op.id != update.id);
        self.active_git_operation.take_if(|op| op.id == update.id);
        match update.state {
            GitOperationState::Failed => {
                if super::outcome::has_banner(update) {
                    self.clear_failure();
                    self.last_failed_git_operation = Some(update.clone());
                }
            }
            GitOperationState::Succeeded => {
                if self
                    .last_failed_git_operation
                    .as_ref()
                    .is_some_and(|failed| settles(update.kind, failed))
                {
                    self.clear_failure();
                }
            }
            GitOperationState::Running | GitOperationState::Cancelled => {}
        }
    }
}

/// Whether `kind` succeeding puts the failure in `failed` behind the user.
fn settles(kind: GitOperationKind, failed: &GitOperationUpdate) -> bool {
    kind.settles(failed.kind)
        // What the push was refused for has been pulled.
        || (kind == GitOperationKind::Pull
            && failed.failure == Some(OperationFailure::PushRejected))
}

/// Focus management state.
pub(crate) struct FocusState {
    /// Where focus goes back to once the open overlays close; see
    /// `Workspace::track_focus`.
    pub overlay_focus: OverlayFocus<WeakFocusHandle>,
    /// The tab and bottom panel view drawn last frame, so focus left on one that
    /// was swapped out can be handed to its replacement.
    pub drawn_panels: DrawnPanels<EntityId>,
    /// Whether the workspace has handed focus to a panel yet.
    ///
    /// One-shot: on a fresh launch nothing in the workspace holds focus, and
    /// gpui resolves an action along the path from the focused node up to the
    /// root — so until a panel has it, every keyboard shortcut lands above the
    /// handlers the workspace attaches and silently does nothing.
    pub initial_focus_taken: bool,
    /// Held by the home screen, which has no panel to take focus. Without it
    /// nothing is focused once the last tab closes, and every shortcut the
    /// home screen lists — Ctrl+O included — does nothing.
    pub home_focus: FocusHandle,
    pub crash_recovery_available: bool,
    pub crash_recovery_shown: bool,
}
