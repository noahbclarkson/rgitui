use std::cmp::Reverse;
use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, uniform_list, App, ClickEvent, Context, ElementId, Entity, EventEmitter, FocusHandle,
    FontWeight, HighlightStyle, Render, ScrollStrategy, SharedString, StyledText,
    UniformListScrollHandle, Window,
};
use rgitui_i18n::{key, t, tp, Message};
use rgitui_theme::{rems_from_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    overlay, overlay_card, KeyBinding, Label, LabelSize, OverlayPlacement, Scrollbar, TextInput,
    TextInputEvent,
};

use crate::keymap;

use crate::CommandId;

/// Pre-computed git context used for context-sensitive command filtering.
/// Computed from GitProject state and passed to predicates.
#[derive(Debug, Clone, Copy, Default)]
pub struct CommandContext {
    /// True when the repository has at least one remote configured.
    pub has_remotes: bool,
    /// True when the worktree has staged or unstaged changes.
    pub has_changes: bool,
    /// True when the worktree is clean (no uncommitted changes).
    pub worktree_clean: bool,
    /// True when the repository is currently bisecting.
    pub is_bisecting: bool,
    /// True when there is at least one stash entry.
    pub has_stashes: bool,
    /// True when there are staged files to commit.
    pub has_staged: bool,
    /// True when a merge, rebase, cherry-pick, or revert is in progress.
    pub in_progress_operation: bool,
    /// True when the user has a GitHub token configured.
    pub has_github_token: bool,
    /// True when the commit graph has more than one commit selected, which is
    /// what the multi-commit operations (squash, for one) need.
    pub has_multi_commit_selection: bool,
    /// True when AI is enabled and the active provider has a key.
    ///
    /// The AI button checked this all along; Ctrl+G and the palette entry
    /// checked only `has_staged`, so turning AI off still let the keyboard
    /// fire a full request and spend tokens.
    pub ai_ready: bool,
    /// True when HEAD was switched away from a local branch that still exists,
    /// so there is a branch to switch back to.
    pub has_previous_branch: bool,
    /// True when a recent operation can be undone.
    pub can_undo: bool,
    /// True when the worktree in view has untracked files.
    pub has_untracked: bool,
}

impl CommandContext {
    /// No-project state: all context flags are false (commands are hidden if they
    /// require specific conditions).
    pub fn none() -> Self {
        Self {
            has_remotes: false,
            has_changes: false,
            worktree_clean: false,
            is_bisecting: false,
            has_stashes: false,
            has_staged: false,
            in_progress_operation: false,
            has_github_token: false,
            has_multi_commit_selection: false,
            ai_ready: false,
            has_previous_branch: false,
            can_undo: false,
            has_untracked: false,
        }
    }

    /// Records whether there is a previous branch to switch back to.
    pub fn with_previous_branch(mut self, has_previous_branch: bool) -> Self {
        self.has_previous_branch = has_previous_branch;
        self
    }

    /// Records whether there is an operation to undo.
    pub fn with_undo(mut self, can_undo: bool) -> Self {
        self.can_undo = can_undo;
        self
    }

    /// Records whether the worktree in view has untracked files.
    pub fn with_untracked(mut self, has_untracked: bool) -> Self {
        self.has_untracked = has_untracked;
        self
    }

    /// Records whether AI generation is currently possible: the feature is on
    /// and the active provider holds a key.
    ///
    /// Kept off [`Self::from_parts`], which maps *repository* state: this comes
    /// from settings, not from the repo.
    pub fn with_ai_ready(mut self, ready: bool) -> Self {
        self.ai_ready = ready;
        self
    }

    /// Records whether the commit graph has more than one commit selected.
    ///
    /// Kept off [`Self::from_parts`], which maps *repository* state: this flag
    /// comes from the graph view's selection and changes far more often.
    pub fn with_multi_commit_selection(mut self, selected: bool) -> Self {
        self.has_multi_commit_selection = selected;
        self
    }

    /// Build a context from primitive inputs. Keeps the `RepoState` →
    /// `worktree_clean` / `is_bisecting` / `in_progress_operation` mapping in
    /// one place so `open_repo`, refresh, and future callers cannot drift.
    pub fn from_parts(
        has_remotes: bool,
        has_changes: bool,
        repo_state: rgitui_git::RepoState,
        has_stashes: bool,
        has_staged: bool,
        has_github_token: bool,
    ) -> Self {
        Self {
            has_remotes,
            has_changes,
            worktree_clean: repo_state.is_clean(),
            is_bisecting: matches!(repo_state, rgitui_git::RepoState::Bisect),
            has_stashes,
            has_staged,
            in_progress_operation: matches!(
                repo_state,
                rgitui_git::RepoState::Merge
                    | rgitui_git::RepoState::Rebase
                    | rgitui_git::RepoState::RebaseInteractive
                    | rgitui_git::RepoState::RebaseMerge
                    | rgitui_git::RepoState::CherryPick
                    | rgitui_git::RepoState::CherryPickSequence
                    | rgitui_git::RepoState::Revert
                    | rgitui_git::RepoState::RevertSequence
            ),
            has_github_token,
            has_multi_commit_selection: false,
            ai_ready: false,
            has_previous_branch: false,
            can_undo: false,
            has_untracked: false,
        }
    }
}

/// A no-op predicate that always shows the command.
pub(crate) const fn always_show(_: CommandContext) -> bool {
    true
}

/// Show only when the user has a GitHub token configured (for PR creation).
pub(crate) const fn has_github_token(ctx: CommandContext) -> bool {
    ctx.has_github_token
}

/// Show only when the repository has at least one remote configured.
pub(crate) const fn has_remotes(ctx: CommandContext) -> bool {
    ctx.has_remotes
}

/// Show only when there are unstaged and/or staged file changes.
pub(crate) const fn has_changes(ctx: CommandContext) -> bool {
    ctx.has_changes
}

/// Show only when there is a previous branch to switch back to.
pub(crate) const fn has_previous_branch(ctx: CommandContext) -> bool {
    ctx.has_previous_branch
}

/// Show only when a recent operation can be undone.
pub(crate) const fn can_undo(ctx: CommandContext) -> bool {
    ctx.can_undo
}

/// Show only when there are untracked files.
pub(crate) const fn has_untracked(ctx: CommandContext) -> bool {
    ctx.has_untracked
}

/// Show only when the repository worktree is clean (no uncommitted changes).
pub(crate) const fn worktree_clean(ctx: CommandContext) -> bool {
    ctx.worktree_clean
}

/// Show only when the repository is currently bisecting.
pub(crate) const fn is_bisecting(ctx: CommandContext) -> bool {
    ctx.is_bisecting
}

/// Show only when there is at least one stash entry.
pub(crate) const fn has_stashes(ctx: CommandContext) -> bool {
    ctx.has_stashes
}

/// Show only when there are staged files to commit.
pub(crate) const fn has_staged(ctx: CommandContext) -> bool {
    ctx.has_staged
}

/// Show only when AI generation can actually run: something is staged, the
/// feature is enabled, and the active provider has a key.
///
/// The single predicate the button, the keybinding and the palette all share,
/// so the keyboard and the mouse cannot disagree about availability.
pub(crate) const fn ai_ready(ctx: CommandContext) -> bool {
    ctx.has_staged && ctx.ai_ready
}

/// Show only when in a merge, rebase, cherry-pick, or revert in-progress state.
pub(crate) const fn in_progress_operation(ctx: CommandContext) -> bool {
    ctx.in_progress_operation
}

/// Show only when the commit graph has two or more commits selected.
pub(crate) const fn has_multi_commit_selection(ctx: CommandContext) -> bool {
    ctx.has_multi_commit_selection
}

/// A palette row.
///
/// Deliberately carries no shortcut field: the keystroke hint is read from
/// [`crate::keymap::shortcut`] at render time, so it always shows the binding
/// the user's `keymap.json` produced rather than a literal that goes stale the
/// moment either the registry or the user's keymap changes.
///
/// The text is held as message keys and translated where it is matched and
/// drawn, so the palette follows a change of language without being rebuilt.
#[derive(Clone)]
pub struct PaletteCommand {
    pub id: CommandId,
    /// Message key of the label, `Category: Name` in English.
    label: &'static str,
    /// Message key of the one-sentence description.
    description: &'static str,
    /// Message key of the category, which a search also matches.
    category: &'static str,
    /// Context predicate — evaluated at filter-time to determine visibility.
    predicate: fn(CommandContext) -> bool,
}

impl PaletteCommand {
    /// The availability predicate. Must agree with the `commands!` registry;
    /// `palette_predicates_match_the_registry` enforces that.
    #[cfg(test)]
    pub(crate) fn predicate(&self) -> fn(CommandContext) -> bool {
        self.predicate
    }

    fn new(
        id: CommandId,
        label: &'static str,
        description: &'static str,
        category: &'static str,
    ) -> Self {
        Self {
            id,
            label,
            description,
            category,
            predicate: always_show,
        }
    }

    /// The label in the active language.
    pub fn label(&self) -> SharedString {
        rgitui_i18n::translate(self.label)
    }

    /// The description in the active language.
    pub fn description(&self) -> SharedString {
        rgitui_i18n::translate(self.description)
    }

    /// The category in the active language.
    pub fn category(&self) -> SharedString {
        rgitui_i18n::translate(self.category)
    }

    fn with_predicate(mut self, pred: fn(CommandContext) -> bool) -> Self {
        self.predicate = pred;
        self
    }
}

#[derive(Debug, Clone)]
pub enum CommandPaletteEvent {
    CommandSelected(CommandId),
    Dismissed,
}

/// One row of the filtered list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PaletteMatch {
    /// Index into [`CommandPalette::commands`].
    index: usize,
    /// Whether the command can run in the current repository state. Rows that
    /// cannot are listed after the rest, only while searching, with the reason
    /// in place of their description, so a search for "push" in a repository
    /// with no remote says why instead of finding nothing.
    available: bool,
}

/// How many commands the palette remembers as recently run.
const RECENT_LIMIT: usize = 8;

pub struct CommandPalette {
    visible: bool,
    query_editor: Entity<TextInput>,
    commands: Vec<PaletteCommand>,
    filtered: Vec<PaletteMatch>,
    selected_index: usize,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    /// Pre-computed git context for context-sensitive command filtering.
    context: CommandContext,
    /// What Undo would take back, shown in place of its description.
    undo_label: Option<Message>,
    /// Commands run from the palette this session, most recent first. They
    /// lead the list when the query is empty, as in Zed's palette, so running
    /// the same command again is Ctrl+Shift+P, Enter.
    recent: Vec<CommandId>,
}

impl EventEmitter<CommandPaletteEvent> for CommandPalette {}

/// Every command offered in the command palette, with its label, category
/// and availability predicate.
///
/// Pure so the registry tests can check it against the `commands!` table
/// without a window: `hidden_commands_are_the_ones_absent_from_the_palette`
/// pins membership and `palette_predicates_match_the_registry` pins the
/// predicates.
pub(crate) fn palette_commands() -> Vec<PaletteCommand> {
    // Context-sensitive predicates:
    //   has_remotes  — only when remotes are configured
    //   has_staged   — only when files are staged
    //   has_changes  — only when worktree has unstaged/staged changes
    //   has_stashes  — only when stash entries exist
    //   worktree_clean — only when no uncommitted changes
    //   is_bisecting — only when a bisect is in progress
    //   in_progress_operation — only during merge/rebase/cherry-pick
    //   always_show  — no context restriction
    vec![
        PaletteCommand::new(
            CommandId::Fetch,
            key!("palette.command.fetch"),
            key!("palette.description.fetch"),
            key!("palette.category.git"),
        )
        .with_predicate(has_remotes),
        PaletteCommand::new(
            CommandId::Pull,
            key!("palette.command.pull"),
            key!("palette.description.pull"),
            key!("palette.category.git"),
        )
        .with_predicate(has_remotes),
        PaletteCommand::new(
            CommandId::PullAutostash,
            key!("palette.command.pull_autostash"),
            key!("palette.description.pull_autostash"),
            key!("palette.category.git"),
        )
        .with_predicate(has_remotes),
        PaletteCommand::new(
            CommandId::Push,
            key!("palette.command.push"),
            key!("palette.description.push"),
            key!("palette.category.git"),
        )
        .with_predicate(has_remotes),
        PaletteCommand::new(
            CommandId::PushAll,
            key!("palette.command.push_all"),
            key!("palette.description.push_all"),
            key!("palette.category.git"),
        )
        .with_predicate(has_remotes),
        PaletteCommand::new(
            CommandId::PullAll,
            key!("palette.command.pull_all"),
            key!("palette.description.pull_all"),
            key!("palette.category.git"),
        )
        .with_predicate(has_remotes),
        PaletteCommand::new(
            CommandId::ForcePush,
            key!("palette.command.force_push"),
            key!("palette.description.force_push"),
            key!("palette.category.git"),
        )
        .with_predicate(has_remotes),
        PaletteCommand::new(
            CommandId::Commit,
            key!("palette.command.commit"),
            key!("palette.description.commit"),
            key!("palette.category.git"),
        )
        .with_predicate(has_staged),
        PaletteCommand::new(
            CommandId::StageAll,
            key!("palette.command.stage_all"),
            key!("palette.description.stage_all"),
            key!("palette.category.git"),
        )
        .with_predicate(has_changes),
        PaletteCommand::new(
            CommandId::UnstageAll,
            key!("palette.command.unstage_all"),
            key!("palette.description.unstage_all"),
            key!("palette.category.git"),
        )
        .with_predicate(has_changes),
        PaletteCommand::new(
            CommandId::StashSave,
            key!("palette.command.stash_save"),
            key!("palette.description.stash_save"),
            key!("palette.category.git"),
        )
        .with_predicate(has_changes),
        PaletteCommand::new(
            CommandId::StashPop,
            key!("palette.command.stash_pop"),
            key!("palette.description.stash_pop"),
            key!("palette.category.git"),
        )
        .with_predicate(has_stashes),
        PaletteCommand::new(
            CommandId::StashApply,
            key!("palette.command.stash_apply"),
            key!("palette.description.stash_apply"),
            key!("palette.category.git"),
        )
        .with_predicate(has_stashes),
        PaletteCommand::new(
            CommandId::StashDrop,
            key!("palette.command.stash_drop"),
            key!("palette.description.stash_drop"),
            key!("palette.category.git"),
        )
        .with_predicate(has_stashes),
        PaletteCommand::new(
            CommandId::CreateBranch,
            key!("palette.command.create_branch"),
            key!("palette.description.create_branch"),
            key!("palette.category.git"),
        ),
        PaletteCommand::new(
            CommandId::SwitchBranch,
            key!("palette.command.switch_branch"),
            key!("palette.description.switch_branch"),
            key!("palette.category.git"),
        ),
        PaletteCommand::new(
            CommandId::SwitchToPreviousBranch,
            key!("palette.command.switch_to_previous_branch"),
            key!("palette.description.switch_to_previous_branch"),
            key!("palette.category.git"),
        )
        .with_predicate(has_previous_branch),
        PaletteCommand::new(
            CommandId::DeleteBranch,
            key!("palette.command.delete_branch"),
            key!("palette.description.delete_branch"),
            key!("palette.category.git"),
        ),
        PaletteCommand::new(
            CommandId::RenameBranch,
            key!("palette.command.rename_branch"),
            key!("palette.description.rename_branch"),
            key!("palette.category.git"),
        ),
        PaletteCommand::new(
            CommandId::MergeBranch,
            key!("palette.command.merge_branch"),
            key!("palette.description.merge_branch"),
            key!("palette.category.git"),
        )
        .with_predicate(worktree_clean),
        PaletteCommand::new(
            CommandId::CreateTag,
            key!("palette.command.create_tag"),
            key!("palette.description.create_tag"),
            key!("palette.category.git"),
        ),
        PaletteCommand::new(
            CommandId::CreateWorktree,
            key!("palette.command.create_worktree"),
            key!("palette.description.create_worktree"),
            key!("palette.category.git"),
        ),
        PaletteCommand::new(
            CommandId::CreatePr,
            key!("palette.command.create_pr"),
            key!("palette.description.create_pr"),
            key!("palette.category.git"),
        )
        .with_predicate(has_github_token),
        PaletteCommand::new(
            CommandId::CherryPick,
            key!("palette.command.cherry_pick"),
            key!("palette.description.cherry_pick"),
            key!("palette.category.git"),
        )
        .with_predicate(worktree_clean),
        PaletteCommand::new(
            CommandId::RevertCommit,
            key!("palette.command.revert_commit"),
            key!("palette.description.revert_commit"),
            key!("palette.category.git"),
        )
        .with_predicate(worktree_clean),
        PaletteCommand::new(
            CommandId::InteractiveRebase,
            key!("palette.command.interactive_rebase"),
            key!("palette.description.interactive_rebase"),
            key!("palette.category.git"),
        )
        .with_predicate(worktree_clean),
        PaletteCommand::new(
            CommandId::DiscardAll,
            key!("palette.command.discard_all"),
            key!("palette.description.discard_all"),
            key!("palette.category.git"),
        )
        .with_predicate(has_changes),
        PaletteCommand::new(
            CommandId::CleanUntracked,
            key!("palette.command.clean_untracked"),
            key!("palette.description.clean_untracked"),
            key!("palette.category.git"),
        )
        .with_predicate(has_untracked),
        PaletteCommand::new(
            CommandId::ResetHard,
            key!("palette.command.reset_hard"),
            key!("palette.description.reset_hard"),
            key!("palette.category.git"),
        )
        .with_predicate(has_changes),
        PaletteCommand::new(
            CommandId::AbortOperation,
            key!("palette.command.abort_operation"),
            key!("palette.description.abort_operation"),
            key!("palette.category.git"),
        )
        .with_predicate(in_progress_operation),
        PaletteCommand::new(
            CommandId::ContinueMerge,
            key!("palette.command.continue_merge"),
            key!("palette.description.continue_merge"),
            key!("palette.category.git"),
        )
        .with_predicate(in_progress_operation),
        PaletteCommand::new(
            CommandId::ToggleDiffMode,
            key!("palette.command.toggle_diff_mode"),
            key!("palette.description.toggle_diff_mode"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::DiffViewOptions,
            key!("palette.command.diff_view_options"),
            key!("palette.description.diff_view_options"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::DiffToggleWrap,
            key!("palette.command.diff_toggle_wrap"),
            key!("palette.description.diff_toggle_wrap"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::DiffToggleWhitespace,
            key!("palette.command.diff_toggle_whitespace"),
            key!("palette.description.diff_toggle_whitespace"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::ToggleFileView,
            key!("palette.command.toggle_file_view"),
            key!("palette.description.toggle_file_view"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::TogglePreview,
            key!("palette.command.toggle_preview"),
            key!("palette.description.toggle_preview"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::ToggleGraph,
            key!("palette.command.toggle_graph"),
            key!("palette.description.toggle_graph"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::Search,
            key!("palette.command.search"),
            key!("palette.description.search"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::AiMessage,
            key!("palette.command.ai_message"),
            key!("palette.description.ai_message"),
            key!("palette.category.ai"),
        )
        .with_predicate(ai_ready),
        PaletteCommand::new(
            CommandId::Refresh,
            key!("palette.command.refresh"),
            key!("palette.description.refresh"),
            key!("palette.category.git"),
        ),
        PaletteCommand::new(
            CommandId::Settings,
            key!("palette.command.settings"),
            key!("palette.description.settings"),
            key!("palette.category.preferences"),
        ),
        PaletteCommand::new(
            CommandId::OpenRepo,
            key!("palette.command.open_repo"),
            key!("palette.description.open_repo"),
            key!("palette.category.file"),
        ),
        PaletteCommand::new(
            CommandId::Quit,
            key!("palette.command.quit"),
            key!("palette.description.quit"),
            key!("palette.category.file"),
        ),
        PaletteCommand::new(
            CommandId::WorkspaceHome,
            key!("palette.command.workspace_home"),
            key!("palette.description.workspace_home"),
            key!("palette.category.workspace"),
        ),
        PaletteCommand::new(
            CommandId::RestoreLastWorkspace,
            key!("palette.command.restore_last_workspace"),
            key!("palette.description.restore_last_workspace"),
            key!("palette.category.workspace"),
        ),
        PaletteCommand::new(
            CommandId::SwitchWorkspace,
            key!("palette.command.switch_workspace"),
            key!("palette.description.switch_workspace"),
            key!("palette.category.workspace"),
        ),
        PaletteCommand::new(
            CommandId::NewWorkspace,
            key!("palette.command.new_workspace"),
            key!("palette.description.new_workspace"),
            key!("palette.category.workspace"),
        ),
        PaletteCommand::new(
            CommandId::RenameWorkspace,
            key!("palette.command.rename_workspace"),
            key!("palette.description.rename_workspace"),
            key!("palette.category.workspace"),
        ),
        PaletteCommand::new(
            CommandId::DuplicateWorkspace,
            key!("palette.command.duplicate_workspace"),
            key!("palette.description.duplicate_workspace"),
            key!("palette.category.workspace"),
        ),
        PaletteCommand::new(
            CommandId::DeleteWorkspace,
            key!("palette.command.delete_workspace"),
            key!("palette.description.delete_workspace"),
            key!("palette.category.workspace"),
        ),
        PaletteCommand::new(
            CommandId::ToggleSidebar,
            key!("palette.command.toggle_sidebar"),
            key!("palette.description.toggle_sidebar"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::ToggleRightPanel,
            key!("palette.command.toggle_right_panel"),
            key!("palette.description.toggle_right_panel"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::ToggleFocusMode,
            key!("palette.command.toggle_focus_mode"),
            key!("palette.description.toggle_focus_mode"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::Shortcuts,
            key!("palette.command.shortcuts"),
            key!("palette.description.shortcuts"),
            key!("palette.category.help"),
        ),
        PaletteCommand::new(
            CommandId::OpenKeymap,
            key!("palette.command.open_keymap"),
            key!("palette.description.open_keymap"),
            key!("palette.category.preferences"),
        ),
        PaletteCommand::new(
            CommandId::Blame,
            key!("palette.command.blame"),
            key!("palette.description.blame"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::FileHistory,
            key!("palette.command.file_history"),
            key!("palette.description.file_history"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::CopyDiffAsPatch,
            key!("palette.command.copy_diff_as_patch"),
            key!("palette.description.copy_diff_as_patch"),
            key!("palette.category.edit"),
        ),
        PaletteCommand::new(
            CommandId::CopyDiffNewLines,
            key!("palette.command.copy_diff_new_lines"),
            key!("palette.description.copy_diff_new_lines"),
            key!("palette.category.edit"),
        ),
        PaletteCommand::new(
            CommandId::CopyDiffOldLines,
            key!("palette.command.copy_diff_old_lines"),
            key!("palette.description.copy_diff_old_lines"),
            key!("palette.category.edit"),
        ),
        PaletteCommand::new(
            CommandId::CopyDiffWithLineNumbers,
            key!("palette.command.copy_diff_with_line_numbers"),
            key!("palette.description.copy_diff_with_line_numbers"),
            key!("palette.category.edit"),
        ),
        PaletteCommand::new(
            CommandId::Undo,
            key!("palette.command.undo"),
            key!("palette.description.undo"),
            key!("palette.category.edit"),
        )
        .with_predicate(can_undo),
        PaletteCommand::new(
            CommandId::BisectStart,
            key!("palette.command.bisect_start"),
            key!("palette.description.bisect_start"),
            key!("palette.category.git"),
        )
        .with_predicate(worktree_clean),
        PaletteCommand::new(
            CommandId::BisectGood,
            key!("palette.command.bisect_good"),
            key!("palette.description.bisect_good"),
            key!("palette.category.git"),
        )
        .with_predicate(is_bisecting),
        PaletteCommand::new(
            CommandId::BisectBad,
            key!("palette.command.bisect_bad"),
            key!("palette.description.bisect_bad"),
            key!("palette.category.git"),
        )
        .with_predicate(is_bisecting),
        PaletteCommand::new(
            CommandId::BisectReset,
            key!("palette.command.bisect_reset"),
            key!("palette.description.bisect_reset"),
            key!("palette.category.git"),
        )
        .with_predicate(is_bisecting),
        PaletteCommand::new(
            CommandId::BisectSkip,
            key!("palette.command.bisect_skip"),
            key!("palette.description.bisect_skip"),
            key!("palette.category.git"),
        )
        .with_predicate(is_bisecting),
        PaletteCommand::new(
            CommandId::Reflog,
            key!("palette.command.reflog"),
            key!("palette.description.reflog"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::Submodules,
            key!("palette.command.submodules"),
            key!("palette.description.submodules"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::WorktreesOverview,
            key!("palette.command.worktrees_overview"),
            key!("palette.description.worktrees_overview"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::ReviewChanges,
            key!("palette.command.review_changes"),
            key!("palette.description.review_changes"),
            key!("palette.category.git"),
        ),
        PaletteCommand::new(
            CommandId::PruneWorktrees,
            key!("palette.command.prune_worktrees"),
            key!("palette.description.prune_worktrees"),
            key!("palette.category.git"),
        ),
        PaletteCommand::new(
            CommandId::Bisect,
            key!("palette.command.bisect"),
            key!("palette.description.bisect"),
            key!("palette.category.view"),
        )
        .with_predicate(is_bisecting),
        PaletteCommand::new(
            CommandId::GlobalSearch,
            key!("palette.command.global_search"),
            key!("palette.description.global_search"),
            key!("palette.category.search"),
        ),
        PaletteCommand::new(
            CommandId::ToggleIssues,
            key!("palette.command.toggle_issues"),
            key!("palette.description.toggle_issues"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::TogglePullRequests,
            key!("palette.command.toggle_pull_requests"),
            key!("palette.description.toggle_pull_requests"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::ToggleBranchHealth,
            key!("palette.command.toggle_branch_health"),
            key!("palette.description.toggle_branch_health"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::ToggleStashes,
            key!("palette.command.toggle_stashes"),
            key!("palette.description.toggle_stashes"),
            key!("palette.category.view"),
        ),
        PaletteCommand::new(
            CommandId::StashBranch,
            key!("palette.command.stash_branch"),
            key!("palette.description.stash_branch"),
            key!("palette.category.git"),
        )
        .with_predicate(has_stashes),
        PaletteCommand::new(
            CommandId::OpenThemeEditor,
            key!("palette.command.open_theme_editor"),
            key!("palette.description.open_theme_editor"),
            key!("palette.category.view"),
        ),
    ]
}

/// Orders the palette rows for `query`, which is already lower-cased.
///
/// With no query: every available command, the recently run ones first in the
/// order they were run, then the rest in the order the palette declares them.
/// With a query: the available matches best first, then the matches that
/// cannot run right now, best first, so they never push a runnable command
/// down — unless a command is named by the query and nothing that can run is:
/// Enter would then run something the user did not ask for.
fn filter_commands(
    commands: &[PaletteCommand],
    context: CommandContext,
    query: &str,
    recent: &[CommandId],
) -> Vec<PaletteMatch> {
    let available = |command: &PaletteCommand| (command.predicate)(context);

    if query.is_empty() {
        let mut rows: Vec<PaletteMatch> = recent
            .iter()
            .filter_map(|id| commands.iter().position(|command| command.id == *id))
            .filter(|&index| available(&commands[index]))
            .map(|index| PaletteMatch {
                index,
                available: true,
            })
            .collect();
        rows.extend(
            commands
                .iter()
                .enumerate()
                .filter(|(_, command)| available(command) && !recent.contains(&command.id))
                .map(|(index, _)| PaletteMatch {
                    index,
                    available: true,
                }),
        );
        return rows;
    }

    let mut scored: Vec<(PaletteMatch, MatchRank)> = commands
        .iter()
        .enumerate()
        .filter_map(|(index, command)| {
            rank_command(command, query).map(|rank| {
                (
                    PaletteMatch {
                        index,
                        available: available(command),
                    },
                    rank,
                )
            })
        })
        .collect();
    let runnable_is_named = scored
        .iter()
        .any(|(row, rank)| row.available && rank.0 >= TIER_WORD);
    let group = |row: &PaletteMatch, rank: &MatchRank| {
        if row.available {
            1
        } else if rank.0 >= TIER_WORD && !runnable_is_named {
            0
        } else {
            2
        }
    };
    // The best rank first within each group; the sort is stable, so equal
    // ranks keep the declared order.
    scored.sort_by_key(|(row, rank)| (group(row, rank), Reverse(*rank)));
    scored.into_iter().map(|(row, _)| row).collect()
}

/// How well a command matches the query. Compared as a tuple: the tier first,
/// then the shorter name where the name is what matched, then the fuzzy score.
type MatchRank = (u8, Reverse<usize>, usize);

/// The letters appear in order, scattered.
const TIER_SCATTERED: u8 = 0;
/// The label or id contains the query somewhere.
const TIER_CONTAINS: u8 = 1;
/// A word of the name starts with the query.
const TIER_WORD: u8 = 2;
/// The name starts with the query.
const TIER_PREFIX: u8 = 3;
/// The query is the name.
const TIER_EXACT: u8 = 4;

/// The name part of a palette label: `"Git: Stash"` is `"Stash"`.
fn command_name(label: &str) -> &str {
    label.split_once(": ").map_or(label, |(_, name)| name)
}

/// Byte offsets in `text` where a word starts.
fn word_starts(text: &str) -> impl Iterator<Item = usize> + '_ {
    let mut previous: Option<char> = None;
    text.char_indices().filter_map(move |(index, character)| {
        let starts =
            previous.is_none_or(|before| !before.is_alphanumeric()) && character.is_alphanumeric();
        previous = Some(character);
        starts.then_some(index)
    })
}

/// Where in `name` each word of a query of several words starts a word, in
/// order; `None` when one does not. "hard reset" finds "Reset Hard".
fn word_matches(query: &str, name: &str) -> Option<Vec<Range<usize>>> {
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.len() < 2 {
        return None;
    }
    let mut ranges = Vec::with_capacity(words.len());
    for word in words {
        let start = word_starts(name).find(|&start| {
            name[start..].starts_with(word)
                && !ranges
                    .iter()
                    .any(|taken: &Range<usize>| taken.contains(&start))
        })?;
        ranges.push(start..start + word.len());
    }
    ranges.sort_by_key(|range| range.start);
    Some(ranges)
}

/// Ranks `command` for `query` (lower-cased), or `None` when it does not match.
///
/// A scattered-letter match alone ranked "Workspace: Restore Last" above
/// "Git: Stash" for "sta". Typed text is nearly always the start of a word in
/// the name, so what matched decides first, and among names it is the shortest:
/// "push" is Push before it is Push All.
fn rank_command(command: &PaletteCommand, query: &str) -> Option<MatchRank> {
    let label = command.label().to_lowercase();
    let name = command_name(&label);
    let id = command.id.as_str().to_lowercase();
    let category = command.category().to_lowercase();
    let fuzzy = [label.as_str(), id.as_str(), category.as_str()]
        .iter()
        .filter_map(|target| rgitui_ui::fuzzy_score(query, target))
        .max();
    let every_word = word_matches(query, name).is_some();
    if fuzzy.is_none() && !every_word {
        return None;
    }
    let query = query.trim_end();
    let tier = if name == query {
        TIER_EXACT
    } else if name.starts_with(query) {
        TIER_PREFIX
    } else if word_starts(name).any(|start| name[start..].starts_with(query)) {
        TIER_WORD
    } else if every_word || label.contains(query) || id.contains(query) {
        TIER_CONTAINS
    } else {
        TIER_SCATTERED
    };
    let length = if tier >= TIER_WORD { name.len() } else { 0 };
    Some((tier, Reverse(length), fuzzy.unwrap_or(0)))
}

/// The byte ranges of `target` to highlight for `query`.
///
/// When the name part of the label contains the query, that run is
/// highlighted, preferring one that starts a word, which is what
/// [`rank_command`] ranked it by. Otherwise each query character takes the
/// first unused matching character, as [`rgitui_ui::fuzzy_score`] does, with
/// touching characters merged into one range.
fn match_ranges(query: &str, target: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let lower = target.to_lowercase();
    // Byte offsets only carry over while lower-casing keeps every length.
    if lower.len() == target.len() {
        let name_start = lower.len() - command_name(&lower).len();
        let name = &lower[name_start..];
        let at_word = word_starts(name).find(|&start| name[start..].starts_with(query));
        if let Some(start) = at_word.or_else(|| name.find(query)) {
            let start = name_start + start;
            return std::iter::once(start..start + query.len()).collect();
        }
        if let Some(ranges) = word_matches(&query.to_lowercase(), name) {
            return ranges
                .into_iter()
                .map(|range| name_start + range.start..name_start + range.end)
                .collect();
        }
    }
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut target_chars = target.char_indices();
    for query_char in query.to_lowercase().chars() {
        let Some((position, matched)) = target_chars
            .by_ref()
            .find(|(_, target_char)| target_char.to_ascii_lowercase() == query_char)
        else {
            return Vec::new();
        };
        let end = position + matched.len_utf8();
        match ranges.last_mut() {
            Some(last) if last.end == position => last.end = end,
            _ => ranges.push(position..end),
        }
    }
    ranges
}

/// Why a command cannot run in `context`, in the active language.
///
/// Keyed on the availability predicate the command was declared with, which
/// `palette_predicates_match_the_registry` keeps in step with the registry.
fn unavailable_reason(
    predicate: fn(CommandContext) -> bool,
    context: CommandContext,
) -> Option<SharedString> {
    use std::ptr::fn_addr_eq;
    type Predicate = fn(CommandContext) -> bool;
    let reasons: [(Predicate, &'static str); 13] = [
        (has_remotes, key!("palette.unavailable.remotes")),
        (has_changes, key!("palette.unavailable.changes")),
        (has_staged, key!("palette.unavailable.staged")),
        (has_stashes, key!("palette.unavailable.stashes")),
        (worktree_clean, key!("palette.unavailable.worktree_clean")),
        (is_bisecting, key!("palette.unavailable.bisecting")),
        (
            in_progress_operation,
            key!("palette.unavailable.in_progress"),
        ),
        (has_github_token, key!("palette.unavailable.github")),
        (
            has_previous_branch,
            key!("palette.unavailable.previous_branch"),
        ),
        (
            has_multi_commit_selection,
            key!("palette.unavailable.multi_selection"),
        ),
        (ai_ready, key!("palette.unavailable.ai")),
        (can_undo, key!("palette.unavailable.undo")),
        (has_untracked, key!("palette.unavailable.untracked")),
    ];
    if fn_addr_eq(predicate, ai_ready as Predicate) && !context.has_staged {
        return Some(t!("palette.unavailable.staged"));
    }
    reasons
        .iter()
        .find(|(candidate, _)| fn_addr_eq(predicate, *candidate))
        .map(|(_, reason)| rgitui_i18n::translate(reason))
}

impl CommandPalette {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let commands = palette_commands();

        let query_editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("palette.placeholder"));
            // The filter-field rule: Escape first clears what was typed, and
            // only an empty query lets Escape close the palette.
            ti.set_clear_on_escape(true);
            ti
        });

        cx.subscribe(
            &query_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed(_) => {
                    this.update_filter(cx);
                    cx.notify();
                }
                TextInputEvent::Submit => {
                    this.select_current(cx);
                }
                TextInputEvent::Blurred => {}
            },
        )
        .detach();

        let filtered = filter_commands(&commands, CommandContext::none(), "", &[]);
        Self {
            visible: false,
            query_editor,
            commands,
            filtered,
            selected_index: 0,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            context: CommandContext::none(),
            undo_label: None,
            recent: Vec::new(),
        }
    }

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visible = !self.visible;
        if self.visible {
            self.query_editor.update(cx, |editor, cx| {
                editor.clear(cx);
            });
            self.selected_index = 0;
            self.update_filter(cx);
            self.query_editor.update(cx, |editor, cx| {
                editor.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        cx.emit(CommandPaletteEvent::Dismissed);
        cx.notify();
    }

    /// Update the git context used for context-sensitive command filtering.
    /// Called by the workspace whenever the project state changes.
    pub fn set_context(&mut self, context: CommandContext) {
        self.context = context;
    }

    /// Say what Undo would take back.
    pub fn set_undo_label(&mut self, label: Option<Message>) {
        self.undo_label = label;
    }

    fn update_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.query_editor.read(cx).text().trim().to_lowercase();
        self.filtered = filter_commands(&self.commands, self.context, &query, &self.recent);
        self.selected_index = 0;
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn select_current(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.filtered.get(self.selected_index).copied() {
            self.run(row, cx);
        }
    }

    /// Runs the command in `row`, or does nothing when it cannot run: its
    /// reason is already on screen.
    fn run(&mut self, row: PaletteMatch, cx: &mut Context<Self>) {
        if !row.available {
            return;
        }
        let cmd_id = self.commands[row.index].id;
        self.recent.retain(|id| *id != cmd_id);
        self.recent.insert(0, cmd_id);
        self.recent.truncate(RECENT_LIMIT);
        self.visible = false;
        cx.emit(CommandPaletteEvent::CommandSelected(cmd_id));
        cx.notify();
    }

    /// Runs a keyboard command scoped to `CommandPalette` or to the shared
    /// `List` group.
    ///
    /// Enter is propagated so the query field's own submission runs the
    /// highlighted command exactly once.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            CommandId::SelectPrev => self.select_row(self.selected_index.saturating_sub(1), cx),
            CommandId::SelectNext => self.select_row(self.selected_index + 1, cx),
            CommandId::SelectFirst => self.select_row(0, cx),
            CommandId::SelectLast => self.select_row(self.filtered.len().saturating_sub(1), cx),
            _ => cx.propagate(),
        }
    }

    /// PageUp and PageDown move the highlight a screenful. Home and End stay
    /// with the query field, which has the focus, as in every search field.
    fn on_key_down(&mut self, event: &gpui::KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let page = VISIBLE_ROWS - 1;
        match event.keystroke.key.as_str() {
            "pageup" => self.select_row(self.selected_index.saturating_sub(page), cx),
            "pagedown" => self.select_row(self.selected_index + page, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Moves the highlight, clamped to the filtered list, and scrolls to it.
    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.filtered.is_empty() {
            return;
        }
        let row = row.min(self.filtered.len() - 1);
        if row == self.selected_index {
            return;
        }
        self.selected_index = row;
        self.scroll_handle
            .scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
    }
}

/// Height of one palette row.
const ROW_HEIGHT: f32 = 32.;
/// Rows visible before the list scrolls.
const VISIBLE_ROWS: usize = 10;

impl Render for CommandPalette {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("command-palette").into_any_element();
        }

        let colors = cx.colors().clone();
        let query = self.query_editor.read(cx).text().trim().to_owned();
        let filtered_count = self.filtered.len();

        let mut modal = overlay_card("command-palette-modal", cx)
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "CommandPalette List",
                    &["Menu"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .w(px(640.))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_move(|_, _, cx| {
                cx.stop_propagation();
            });

        modal = modal.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .border_b_1()
                .border_color(colors.border)
                .child(div().flex_1().min_w_0().child(self.query_editor.clone())),
        );

        if filtered_count > 0 {
            let selected_index = self.selected_index;
            let selected_bg = colors.element_selected;
            let hover_bg = colors.ghost_element_hover;
            let accent = colors.text_accent;
            let context = self.context;
            let undo_label = self.undo_label.clone();

            let commands: Arc<Vec<PaletteCommand>> = Arc::new(self.commands.clone());
            let filtered: Arc<Vec<PaletteMatch>> = Arc::new(self.filtered.clone());
            let query: Arc<str> = query.to_lowercase().into();
            let view = cx.weak_entity();

            let list_height = filtered_count.min(VISIBLE_ROWS) as f32 * ROW_HEIGHT;

            let list = uniform_list(
                "palette-results",
                filtered_count,
                move |range: Range<usize>, _window: &mut Window, cx: &mut App| {
                    // Read once per rendered range: the hint has to be the
                    // binding in force, not a literal baked into the row.
                    let summary = keymap::summary(cx);
                    range
                        .map(|display_idx| {
                            let row = filtered[display_idx];
                            let cmd = &commands[row.index];
                            let is_selected = display_idx == selected_index;
                            let cmd_id = cmd.id;
                            let label = cmd.label();

                            // The query is matched against the label first;
                            // a hit only on the id or the category is not
                            // drawn, since those are not on screen.
                            let highlights: Vec<(Range<usize>, HighlightStyle)> =
                                match_ranges(&query, &label)
                                    .into_iter()
                                    .map(|range| {
                                        (
                                            range,
                                            HighlightStyle {
                                                color: Some(accent),
                                                font_weight: Some(FontWeight::SEMIBOLD),
                                                ..HighlightStyle::default()
                                            },
                                        )
                                    })
                                    .collect();

                            let secondary: Option<SharedString> = if row.available {
                                Some(match &undo_label {
                                    Some(label) if cmd.id == CommandId::Undo => label.translated(),
                                    _ => cmd.description(),
                                })
                            } else {
                                unavailable_reason(cmd.predicate, context)
                            };

                            let view_click = view.clone();
                            let mut item = div()
                                .id(ElementId::NamedInteger(
                                    "palette-cmd".into(),
                                    display_idx as u64,
                                ))
                                .flex()
                                .flex_row()
                                .items_center()
                                .w_full()
                                .h(rems_from_px(ROW_HEIGHT))
                                .px_2()
                                .gap_3()
                                .rounded_medium()
                                // Hover never restyles the selected row. On the
                                // frame the palette opens under a resting
                                // pointer, gpui can still report the previous
                                // frame's hover against a new row, and a hover
                                // style there replaced the selection fill, so
                                // the keyboard selection was invisible until
                                // the mouse moved.
                                .when(is_selected, move |el| el.bg(selected_bg))
                                .when(row.available, |el| el.cursor_pointer())
                                .when(row.available && !is_selected, |el| {
                                    el.hover(move |s| s.bg(hover_bg))
                                })
                                .on_click(move |_: &ClickEvent, _, cx| {
                                    view_click.update(cx, |this, cx| this.run(row, cx)).ok();
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .text_sm()
                                        .whitespace_nowrap()
                                        .text_color(if row.available {
                                            colors.text
                                        } else {
                                            colors.text_disabled
                                        })
                                        .child(StyledText::new(label).with_highlights(highlights)),
                                )
                                .child(div().flex_1().min_w_0().when_some(
                                    secondary,
                                    |slot, text| {
                                        slot.child(
                                            Label::new(text)
                                                .size(LabelSize::XSmall)
                                                .color(if row.available {
                                                    Color::Muted
                                                } else {
                                                    Color::Placeholder
                                                })
                                                .truncate(),
                                        )
                                    },
                                ));

                            // The first binding only: a row is not the place
                            // to list every alternative. The shortcuts sheet
                            // shows them all.
                            if let Some(binding) = summary
                                .command(cmd_id)
                                .and_then(|entry| entry.bindings.first())
                            {
                                item = item.child(KeyBinding::new(binding.display.clone()).color(
                                    if binding.is_user_defined() {
                                        Color::Info
                                    } else {
                                        Color::Muted
                                    },
                                ));
                            }

                            item.into_any_element()
                        })
                        .collect()
                },
            )
            .h(rems_from_px(list_height))
            .track_scroll(&self.scroll_handle);

            modal = modal.child(div().p_1().child(list).child(
                Scrollbar::vertical("palette-scrollbar", self.scroll_handle.clone()).overlay(),
            ));
        } else {
            modal = modal.child(
                div().id("palette-empty").w_full().px_4().py_3().child(
                    Label::new(t!("palette.no_match", query = query.clone()))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            );
        }

        modal = modal.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_4()
                .border_t_1()
                .border_color(colors.border)
                .child(
                    Label::new(t!("palette.hint.navigate"))
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                )
                .child(
                    Label::new(t!("palette.hint.run"))
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                )
                .child(
                    Label::new(if self.query_editor.read(cx).is_empty() {
                        t!("palette.hint.dismiss")
                    } else {
                        t!("palette.hint.clear")
                    })
                    .size(LabelSize::XSmall)
                    .color(Color::Placeholder),
                )
                .when(!query.is_empty() && filtered_count > 0, |footer| {
                    let available = self.filtered.iter().filter(|row| row.available).count();
                    footer.child(div().flex_1()).child(
                        Label::new(tp!("palette.result_count", available))
                            .size(LabelSize::XSmall)
                            .color(Color::Placeholder),
                    )
                }),
        );

        overlay("command-palette-backdrop", OverlayPlacement::Top, modal)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| this.dismiss(cx)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn command_context_none_all_false() {
        use super::CommandContext;
        let ctx = CommandContext::none();
        assert!(!ctx.has_remotes);
        assert!(!ctx.has_changes);
        assert!(!ctx.worktree_clean);
        assert!(!ctx.is_bisecting);
        assert!(!ctx.has_stashes);
        assert!(!ctx.has_staged);
        assert!(!ctx.in_progress_operation);
        assert!(!ctx.has_github_token);
    }

    #[test]
    fn from_parts_clean_state_sets_worktree_clean() {
        use super::CommandContext;
        let ctx = CommandContext::from_parts(
            false,
            false,
            rgitui_git::RepoState::Clean,
            false,
            false,
            false,
        );
        assert!(ctx.worktree_clean);
        assert!(!ctx.is_bisecting);
        assert!(!ctx.in_progress_operation);
    }

    #[test]
    fn from_parts_bisect_state_sets_only_is_bisecting() {
        use super::CommandContext;
        let ctx = CommandContext::from_parts(
            false,
            false,
            rgitui_git::RepoState::Bisect,
            false,
            false,
            false,
        );
        assert!(!ctx.worktree_clean);
        assert!(ctx.is_bisecting);
        assert!(!ctx.in_progress_operation);
    }

    #[test]
    fn from_parts_in_progress_states_set_in_progress_operation() {
        use super::CommandContext;
        for state in [
            rgitui_git::RepoState::Merge,
            rgitui_git::RepoState::Rebase,
            rgitui_git::RepoState::RebaseInteractive,
            rgitui_git::RepoState::RebaseMerge,
            rgitui_git::RepoState::CherryPick,
            rgitui_git::RepoState::CherryPickSequence,
            rgitui_git::RepoState::Revert,
            rgitui_git::RepoState::RevertSequence,
        ] {
            let ctx = CommandContext::from_parts(false, false, state, false, false, false);
            assert!(
                ctx.in_progress_operation,
                "{:?} should report in_progress_operation",
                state
            );
            assert!(!ctx.worktree_clean, "{:?} should not be clean", state);
            assert!(!ctx.is_bisecting, "{:?} should not be bisecting", state);
        }
    }

    #[test]
    fn from_parts_forwards_primitive_flags() {
        use super::CommandContext;
        // `has_stashes` is the specific flag that motivated the fix — a stash
        // apply/pop/drop must propagate through to the command palette so the
        // `Git: Create Branch from Stash` predicate sees the change.
        let ctx =
            CommandContext::from_parts(true, true, rgitui_git::RepoState::Clean, true, true, true);
        assert!(ctx.has_remotes);
        assert!(ctx.has_changes);
        assert!(ctx.has_stashes);
        assert!(ctx.has_staged);
        assert!(ctx.has_github_token);
    }

    #[test]
    fn from_parts_apply_mailbox_is_neither_in_progress_nor_clean() {
        use super::CommandContext;
        // ApplyMailbox / ApplyMailboxOrRebase exist in `RepoState` but are not
        // listed in `in_progress_operation`. Guard that behaviour so later
        // additions to either side have to update the test deliberately.
        let ctx = CommandContext::from_parts(
            false,
            false,
            rgitui_git::RepoState::ApplyMailbox,
            false,
            false,
            false,
        );
        assert!(!ctx.worktree_clean);
        assert!(!ctx.is_bisecting);
        assert!(!ctx.in_progress_operation);
    }

    #[test]
    fn command_context_update_stashes_persists() {
        use super::CommandContext;
        let mut ctx = CommandContext::none();
        assert!(!ctx.has_stashes);
        ctx.has_stashes = true;
        assert!(ctx.has_stashes);
    }

    #[test]
    fn command_context_update_staged_persists() {
        use super::CommandContext;
        let mut ctx = CommandContext::none();
        assert!(!ctx.has_staged);
        ctx.has_staged = true;
        assert!(ctx.has_staged);
    }

    #[test]
    fn command_context_update_remotes_persists() {
        use super::CommandContext;
        let mut ctx = CommandContext::none();
        assert!(!ctx.has_remotes);
        ctx.has_remotes = true;
        assert!(ctx.has_remotes);
    }

    #[test]
    fn command_context_update_changes_persists() {
        use super::CommandContext;
        let mut ctx = CommandContext::none();
        assert!(!ctx.has_changes);
        ctx.has_changes = true;
        assert!(ctx.has_changes);
    }

    #[test]
    fn a_palette_command_translates_its_keys() {
        use super::{CommandId, PaletteCommand};
        use rgitui_i18n::key;
        let cmd = PaletteCommand::new(
            CommandId::Fetch,
            key!("palette.command.fetch"),
            key!("palette.description.fetch"),
            key!("palette.category.git"),
        );
        assert_eq!(cmd.label().as_ref(), "Git: Fetch");
        assert!(cmd.description().ends_with('.'));
        assert_eq!(cmd.category().as_ref(), "Git");
    }

    /// Every entry names itself the way the palette shows it, `Category:
    /// Name`, with a category that matches the one it is filed under, and a
    /// description that is one sentence.
    #[test]
    fn every_palette_entry_has_a_labelled_category_and_a_sentence() {
        for command in super::palette_commands() {
            let label = command.label();
            let (category, name) = label
                .split_once(": ")
                .unwrap_or_else(|| panic!("{label} has no category"));
            assert_eq!(category, command.category().as_ref(), "{label}");
            assert!(!name.is_empty(), "{label}");
            let description = command.description();
            assert!(description.ends_with('.'), "{description}");
            assert_eq!(
                description.matches(". ").count(),
                0,
                "{label}'s description is more than one sentence: {description}"
            );
        }
    }

    /// The row's keystroke hint is whatever the keymap holds, which is what makes
    /// the old `Ctrl+Shift+F`-for-Fetch drift impossible rather than merely fixed.
    #[test]
    fn a_palette_hint_is_the_keymap_binding() {
        use super::CommandId;
        use crate::keymap::display::KeystrokeStyle;
        use crate::keymap::KeymapSummary;

        let summary = KeymapSummary::defaults(KeystrokeStyle::Words);
        for command in super::palette_commands() {
            let hint = summary.display(command.id);
            let expected = crate::keymap::display::join_bindings(
                command
                    .id
                    .default_bindings()
                    .iter()
                    .filter_map(|(keystrokes, _)| {
                        crate::keymap::humanize_sequence(keystrokes, KeystrokeStyle::Words)
                    })
                    .collect::<Vec<_>>()
                    .iter()
                    .map(String::as_str),
            );
            assert_eq!(
                hint, expected,
                "{}'s palette hint disagrees with its registry binding",
                command.id
            );
        }
        // Fetch is bound `secondary-shift-r`, which is Command on macOS.
        let primary = if cfg!(target_os = "macos") {
            "Cmd+"
        } else {
            "Ctrl+"
        };
        assert_eq!(
            summary.display(CommandId::Fetch).as_deref(),
            Some(format!("{primary}Shift+R").as_str())
        );
    }

    #[test]
    fn palette_command_with_predicate_returns_mutated_copy() {
        use super::{CommandId, PaletteCommand};
        use rgitui_i18n::key;
        let cmd = PaletteCommand::new(
            CommandId::StashPop,
            key!("palette.command.stash_pop"),
            key!("palette.description.stash_pop"),
            key!("palette.category.git"),
        )
        .with_predicate(super::has_stashes);
        assert!(!(cmd.predicate())(super::CommandContext::none()));
        assert_eq!(cmd.label().as_ref(), "Git: Pop Stash");
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    fn context_without_remotes() -> CommandContext {
        CommandContext {
            has_changes: true,
            has_staged: true,
            ..CommandContext::none()
        }
    }

    #[test]
    fn recently_run_commands_lead_an_empty_query() {
        let commands = palette_commands();
        let context = context_without_remotes();
        let rows = filter_commands(&commands, context, "", &[CommandId::StageAll]);
        assert_eq!(commands[rows[0].index].id, CommandId::StageAll);
        assert!(rows.iter().all(|row| row.available));
        assert_eq!(
            rows.iter()
                .filter(|row| commands[row.index].id == CommandId::StageAll)
                .count(),
            1,
            "a recent command is listed once"
        );
    }

    #[test]
    fn unavailable_commands_are_hidden_until_searched_for_then_listed_last() {
        let commands = palette_commands();
        let context = context_without_remotes();

        let browsing = filter_commands(&commands, context, "", &[]);
        assert!(!browsing
            .iter()
            .any(|row| commands[row.index].id == CommandId::Push));

        let searching = filter_commands(&commands, context, "push", &[]);
        let push = searching
            .iter()
            .position(|row| commands[row.index].id == CommandId::Push)
            .expect("push is found");
        assert!(!searching[push].available);
        let first_unavailable = searching
            .iter()
            .position(|row| !row.available)
            .expect("an unavailable row");
        assert!(searching[first_unavailable..]
            .iter()
            .all(|row| !row.available));
    }

    /// Everything a repository needs for the common commands to be available.
    fn context_with_everything() -> CommandContext {
        CommandContext {
            has_changes: true,
            has_staged: true,
            has_stashes: true,
            has_remotes: true,
            ..CommandContext::none()
        }
    }

    /// "push" and Enter used to publish every open repository's branch.
    #[test]
    fn typing_a_command_s_name_selects_that_command() {
        let commands = palette_commands();
        let context = context_with_everything();
        for (query, expected) in [
            ("push", CommandId::Push),
            ("pull", CommandId::Pull),
            ("stash", CommandId::StashSave),
            ("reset", CommandId::ResetHard),
            ("push all", CommandId::PushAll),
        ] {
            let rows = filter_commands(&commands, context, query, &[]);
            assert_eq!(commands[rows[0].index].id, expected, "for \"{query}\"");
        }
    }

    #[test]
    fn a_command_named_but_not_available_is_not_replaced_by_a_weak_match() {
        let commands = palette_commands();
        let clean = CommandContext {
            has_remotes: true,
            ..CommandContext::none()
        };
        let rows = filter_commands(&commands, clean, "reset", &[]);
        assert_eq!(commands[rows[0].index].id, CommandId::ResetHard);
        assert!(!rows[0].available);

        // Something runnable is named too, so it leads.
        let rows = filter_commands(&commands, clean, "sta", &[]);
        assert!(rows[0].available, "{:?}", commands[rows[0].index].id);
    }

    #[test]
    fn an_unavailable_command_says_why() {
        let context = context_without_remotes();
        assert_eq!(
            unavailable_reason(has_remotes, context),
            Some(t!("palette.unavailable.remotes"))
        );
        assert_eq!(
            unavailable_reason(ai_ready, CommandContext::none()),
            Some(t!("palette.unavailable.staged"))
        );
        assert_eq!(
            unavailable_reason(ai_ready, context),
            Some(t!("palette.unavailable.ai"))
        );
        assert_eq!(unavailable_reason(always_show, context), None);
    }

    #[test]
    fn match_ranges_follow_the_scorer_and_merge_neighbours() {
        assert_eq!(match_ranges("sta", "Git: Stash"), vec![5..8]);
        assert_eq!(match_ranges("bra", "Git: Create Branch"), vec![12..15]);
        assert_eq!(match_ranges("gf", "Git: Fetch"), vec![0..1, 5..6]);
    }

    #[test]
    fn the_words_of_a_name_match_in_any_order() {
        let commands = palette_commands();
        let hard = commands
            .iter()
            .find(|command| command.id == CommandId::ResetHard)
            .unwrap();
        assert!(rank_command(hard, "hard reset").is_some());
        assert!(rank_command(hard, "hard rebase").is_none());
        assert_eq!(
            match_ranges("hard reset", "Git: Reset Hard"),
            [5..10, 11..15]
        );
        assert!(word_matches("stash stash", "stash").is_none());
    }

    #[test]
    fn a_word_that_starts_with_the_query_outranks_scattered_letters() {
        let commands = palette_commands();
        let context = CommandContext {
            has_changes: true,
            has_stashes: true,
            ..CommandContext::none()
        };
        let rows = filter_commands(&commands, context, "sta", &[]);
        let first = commands[rows[0].index].label();
        assert!(
            command_name(&first).to_lowercase().starts_with("sta"),
            "{first} ranked first for \"sta\""
        );
        let restore = rows
            .iter()
            .position(|row| commands[row.index].id == CommandId::RestoreLastWorkspace);
        let stash = rows
            .iter()
            .position(|row| commands[row.index].id == CommandId::StashSave)
            .expect("stash matches");
        assert!(restore.is_none_or(|restore| stash < restore));
        assert_eq!(
            match_ranges("xyz", "Git: Fetch"),
            Vec::<Range<usize>>::new()
        );
        assert_eq!(match_ranges("", "Git: Fetch"), Vec::<Range<usize>>::new());
    }
}
