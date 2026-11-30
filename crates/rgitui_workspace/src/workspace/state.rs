use gpui::{Bounds, Entity, EntityId, FocusHandle, Pixels, WeakEntity, WeakFocusHandle};
use rgitui_git::GitOperationUpdate;

use crate::{
    BranchDialog, CommandPalette, CommitPanel, ConfirmDialog, CreatePrDialog, InteractiveRebase,
    RenameDialog, RepoCloneDialog, RepoOpener, ShortcutsHelp, StashBranchDialog, StashSaveDialog,
    TagDialog, ThemeEditorDialog, WorktreeDialog,
};

use super::focus::{DrawnPanels, OverlayFocus};
use super::{ActiveOperation, OperationOutput};

/// Layout dimensions for resizable panels.
pub(crate) struct LayoutState {
    pub sidebar_width: f32,
    pub detail_panel_width: f32,
    pub diff_viewer_height: f32,
    pub commit_input_height: f32,
    /// Whether the commit graph is hidden so the bottom panel fills the center
    /// column. `diff_viewer_height` is kept while hidden, so showing the graph
    /// again restores the split the user had.
    pub graph_hidden: bool,
    pub content_bounds: Bounds<Pixels>,
    pub right_panel_bounds: Bounds<Pixels>,
}

/// Modal dialog entities.
pub(crate) struct DialogState {
    pub branch_dialog: Entity<BranchDialog>,
    pub tag_dialog: Entity<TagDialog>,
    pub rename_dialog: Entity<RenameDialog>,
    pub confirm_dialog: Entity<ConfirmDialog>,
    pub stash_save_dialog: Entity<StashSaveDialog>,
    pub worktree_dialog: Entity<WorktreeDialog>,
    pub stash_branch_dialog: Entity<StashBranchDialog>,
    pub create_pr_dialog: Entity<CreatePrDialog>,
    pub repo_clone_dialog: Entity<RepoCloneDialog>,
}

/// Overlay entities (command palette, settings, etc).
pub(crate) struct OverlayState {
    pub command_palette: Entity<CommandPalette>,
    pub interactive_rebase: Entity<InteractiveRebase>,
    pub repo_opener: Entity<RepoOpener>,
    pub shortcuts_help: Entity<ShortcutsHelp>,
    pub theme_editor: Entity<ThemeEditorDialog>,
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
    pub active_git_operation: Option<GitOperationUpdate>,
    pub last_failed_git_operation: Option<GitOperationUpdate>,
    pub active_operations: Vec<ActiveOperation>,
    pub last_operation_output: Option<OperationOutput>,
    /// The panel the in-flight AI generation writes to. The generator refuses
    /// to start a second generation while one is running, so one slot is all
    /// there can ever be.
    pub ai_target: Option<AiGenerationTarget>,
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
