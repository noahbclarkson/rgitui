use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{
    div, px, ClickEvent, Context, ElementId, Entity, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, Pixels, Render, ScrollHandle, SharedString, Window,
};
use rgitui_ai::{format_tokens, CommitStyle, TokenUsage};
use rgitui_git::{RepoState, UndoneCommit};
use rgitui_i18n::{key, t, tp, Message};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::text_actions;
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, CheckState, Checkbox, Icon, IconButton, IconName, IconSize,
    Label, LabelSize, Scrollbar, TextInput, TextInputEvent, Tooltip,
};

use crate::commit_trailers::{compose_message, take_co_authors, CoAuthor};
use crate::keymap::actions::{Commit, FocusNextPanel, FocusPrevPanel};

/// The header's height at the default UI font size; it grows with the font.
const COMMIT_PANEL_HEADER_HEIGHT: f32 = 34.0;

/// The panel's height in pixels: the height the user dragged it to, or only
/// its header, scaled to the window's `rem_size`, while it is collapsed.
pub(crate) fn commit_panel_height(expanded_height: f32, collapsed: bool, rem_size: Pixels) -> f32 {
    if collapsed {
        f32::from(rgitui_theme::scaled_px(
            COMMIT_PANEL_HEADER_HEIGHT,
            rem_size,
        ))
    } else {
        expanded_height
    }
}

#[derive(Debug, Clone)]
pub enum CommitPanelEvent {
    /// Make a commit. The panel stays as it is, locked, until the workspace
    /// reports back with [`CommitPanel::commit_finished`].
    CommitRequested {
        message: String,
        /// The checkout the message was written for, which is not always the
        /// one in view by the time this is handled.
        worktree_path: Option<PathBuf>,
        amend: bool,
        /// The commit being amended, as the panel showed it.
        replaces: Option<git2::Oid>,
        /// Skip the `pre-commit` and `commit-msg` hooks for this commit.
        skip_hooks: bool,
    },
    GenerateAiMessage,
    /// Regenerate, optionally overriding the configured commit style for this
    /// one request. Belongs at the moment of dissatisfaction, not in a
    /// settings page in another window.
    RegenerateAiMessage {
        style: Option<CommitStyle>,
    },
    /// Ask for three alternative messages to choose from.
    SuggestAiAlternatives,
    CancelAiMessage,
    /// Nothing is configured for AI yet, and the user asked to fix that.
    OpenAiSettings,
    CollapsedChanged,
    /// Amend was switched on with nothing written yet: the workspace answers
    /// with [`CommitPanel::prefill_amend_message`], since only it knows which
    /// commit HEAD is in the worktree being committed to.
    AmendRequested,
}

/// Why the AI button cannot be used right now, or `None` when it can.
///
/// Every entry point (button, Ctrl+G, command palette) resolves through this
/// one predicate, so the keyboard and the mouse cannot disagree about whether
/// the feature is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiBlocker {
    Disabled,
    NoApiKey,
    NothingStaged,
}

impl AiBlocker {
    /// Why the AI button cannot run. The button keeps its short label, so
    /// the header has room for the panel title and the staged count; the
    /// reason lives here, in its tooltip.
    pub fn tooltip(self) -> SharedString {
        match self {
            AiBlocker::Disabled => t!("commit.ai.blocked.disabled.tooltip"),
            AiBlocker::NoApiKey => t!("commit.ai.blocked.no_key.tooltip"),
            AiBlocker::NothingStaged => t!("commit.ai.blocked.nothing_staged.tooltip"),
        }
    }

    /// Whether the button stays clickable.
    ///
    /// Never render a dead end when the fix is one click away: a missing key
    /// and a disabled feature both route to Settings. Only "nothing staged" is
    /// truly inert, and it is self-correcting — the user is about to stage.
    pub fn is_actionable(self) -> bool {
        matches!(self, AiBlocker::Disabled | AiBlocker::NoApiKey)
    }
}

/// Split a commit message into its summary line and body.
pub(crate) fn split_message(message: &str) -> (String, String) {
    match message.find('\n') {
        Some(index) => (
            message[..index].trim().to_string(),
            message[index + 1..].trim().to_string(),
        ),
        None => (message.trim().to_string(), String::new()),
    }
}

/// A pasted commit message, split for the summary and description fields,
/// or `None` when the paste is a single line and belongs in the summary as is.
/// Leading blank lines are dropped, so a message copied with a trailing break
/// or from the middle of a log still lands its first line in the summary.
fn split_pasted_message(text: &str) -> Option<(String, String)> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim();
    if !text.contains('\n') {
        return None;
    }
    Some(split_message(text))
}

/// How many lines of a commit body are longer than the 72 characters git
/// tools wrap at.
fn long_body_lines(body: &str) -> usize {
    body.lines()
        .filter(|line| line.chars().count() > 72)
        .count()
}

/// Resolve whether AI generation can run. Pure, so all three entry points can
/// share it and it is testable without a display.
///
/// Amending needs nothing staged: rewording the last commit describes the
/// commit itself.
pub fn ai_blocker(
    enabled: bool,
    has_api_key: bool,
    staged_count: usize,
    amend: bool,
) -> Option<AiBlocker> {
    if !enabled {
        return Some(AiBlocker::Disabled);
    }
    if !has_api_key {
        return Some(AiBlocker::NoApiKey);
    }
    if staged_count == 0 && !amend {
        return Some(AiBlocker::NothingStaged);
    }
    None
}

/// Which provider and model a generation runs on, as the tooltip and the
/// generating chip name them.
fn ai_model_label(cx: &gpui::App) -> Option<SharedString> {
    let state = cx.try_global::<rgitui_settings::SettingsState>()?;
    let ai = &state.settings().ai;
    Some(t!(
        "commit.ai.model_label",
        provider = ai.provider.display_name(),
        model = ai.model.clone()
    ))
}

/// What the panel is doing about AI right now.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AiState {
    Idle,
    /// Running, with the latest tool-progress line if there is one.
    Generating {
        progress: Option<Message>,
    },
    /// Just finished. Offers Regenerate and Undo for a short window.
    Completed {
        usage: TokenUsage,
    },
    /// Alternatives are waiting to be picked.
    Choosing {
        alternatives: Vec<String>,
        usage: TokenUsage,
    },
    /// Failed, and the panel keeps saying so — a dismissed toast leaves no
    /// trace of why the field is still empty.
    Failed,
}

/// The quiet "1.2k in / 180 out" line, or nothing when the provider reported
/// no usage.
fn usage_label(usage: TokenUsage) -> Option<SharedString> {
    (!usage.is_empty()).then(|| {
        t!(
            "commit.ai.usage",
            input = format_tokens(usage.input),
            output = format_tokens(usage.output)
        )
    })
}

/// Whether the panel folds to its header on its own: nothing to commit,
/// nothing written, nothing running. Pure.
fn auto_collapses(staged_count: usize, amend: bool, fields_empty: bool, ai_idle: bool) -> bool {
    staged_count == 0 && !amend && fields_empty && ai_idle
}

/// A merge, cherry-pick, revert or rebase waiting to be concluded.
///
/// Two values differ whenever git may have prepared another message: in
/// another checkout, or once a commit moved the operation to its next step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoppedOperation {
    pub worktree_path: PathBuf,
    pub state: RepoState,
    pub head: Option<git2::Oid>,
}

/// Why the commit button cannot be used, or `None` when it can.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommitBlocker {
    Committing,
    Generating,
    Conflicts,
    NoSummary,
    NothingStaged,
}

impl CommitBlocker {
    fn tooltip(self) -> SharedString {
        match self {
            CommitBlocker::Committing => t!("commit.blocked.committing"),
            CommitBlocker::Generating => t!("commit.blocked.generating"),
            CommitBlocker::Conflicts => t!("commit.blocked.conflicts"),
            CommitBlocker::NoSummary => t!("commit.blocked.no_summary"),
            CommitBlocker::NothingStaged => t!("commit.blocked.nothing_staged"),
        }
    }
}

/// What [`commit_blocker`] decides from.
#[derive(Debug, Clone, Copy, Default)]
struct CommitReadiness {
    has_summary: bool,
    staged_count: usize,
    amend: bool,
    merging: bool,
    has_conflicts: bool,
    generating: bool,
    committing: bool,
}

/// Whether a commit can be made: it takes a summary, and something staged
/// unless it only rewords the last commit or concludes a merge, which may
/// leave every file as it is.
fn commit_blocker(ready: CommitReadiness) -> Option<CommitBlocker> {
    if ready.committing {
        Some(CommitBlocker::Committing)
    } else if ready.generating {
        // What is there now is about to be replaced.
        Some(CommitBlocker::Generating)
    } else if ready.has_conflicts {
        Some(CommitBlocker::Conflicts)
    } else if ready.staged_count == 0 && !ready.amend && !ready.merging {
        Some(CommitBlocker::NothingStaged)
    } else if !ready.has_summary {
        Some(CommitBlocker::NoSummary)
    } else {
        None
    }
}

/// What was written for one checkout, kept while another is in view.
#[derive(Debug, Clone, Default)]
struct Draft {
    message: PreviousMessage,
    amend: bool,
    amend_target: Option<git2::Oid>,
    amend_prefill: Option<String>,
    stopped: Option<StoppedOperation>,
    operation_prefill: Option<String>,
    skip_hooks_override: Option<bool>,
    committing: bool,
}

pub struct CommitPanel {
    /// The checkout the panel commits to, and the commit it is at.
    worktree_path: Option<PathBuf>,
    head: Option<git2::Oid>,
    has_conflicts: bool,
    /// What was written for the repository's other checkouts.
    drafts: HashMap<PathBuf, Draft>,
    /// A commit is being made from what the panel holds.
    committing: bool,
    form_scroll: ScrollHandle,
    summary_editor: Entity<TextInput>,
    description_editor: Entity<TextInput>,
    amend: bool,
    staged_count: usize,
    ai_state: AiState,
    /// The message the AI replaced, so the overwrite can be undone.
    /// `UndoStack` covers git operations, not the commit editor.
    ai_undo: Option<PreviousMessage>,
    /// Open state of the regenerate style menu.
    regenerate_menu_open: bool,
    focus_handle: FocusHandle,
    co_authors: Vec<CoAuthor>,
    adding_co_author: bool,
    new_author_name: Entity<TextInput>,
    new_author_email: Entity<TextInput>,
    /// Folded by the user.
    collapsed: bool,
    /// Both editors and the co-author list are empty. Cached, because the
    /// layout asks [`Self::is_collapsed`] without a context to read them.
    fields_empty: bool,
    /// The user opened the panel while it had folded itself; it stays open
    /// until the next commit or until the last staged file is unstaged.
    held_open: bool,
    /// The commit amend was switched on for. Once HEAD is another one, amend
    /// goes back off.
    amend_target: Option<git2::Oid>,
    /// The HEAD message amend filled the editors with, so switching amend
    /// back off can take it out again if it was left untouched.
    amend_prefill: Option<String>,
    /// The operation stopped in the checkout being committed to, which the
    /// next commit concludes.
    stopped: Option<StoppedOperation>,
    /// The message git prepared for that commit, once the editors were filled
    /// with it, so it goes away with the operation if left untouched.
    operation_prefill: Option<String>,
    /// Skip hooks for the next commit only, overriding the setting; `None`
    /// follows the setting.
    skip_hooks_override: Option<bool>,
}

/// A snapshot of the commit editors, taken before the AI overwrites them.
#[derive(Debug, Clone, Default)]
struct PreviousMessage {
    summary: String,
    description: String,
    co_authors: Vec<CoAuthor>,
}

impl PreviousMessage {
    fn is_empty(&self) -> bool {
        self.summary.trim().is_empty()
            && self.description.trim().is_empty()
            && self.co_authors.is_empty()
    }
}

impl EventEmitter<CommitPanelEvent> for CommitPanel {}

impl CommitPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let summary_editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("commit.summary.placeholder"));
            ti
        });
        let description_editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx).multiline();
            ti.set_placeholder_message(key!("commit.description.placeholder"));
            ti.set_font_size(rgitui_theme::rems_from_px(12.0));
            ti.set_line_limits(4, 14);
            ti
        });
        let new_author_name = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("commit.co_author_name.placeholder"));
            ti
        });
        let new_author_email = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("commit.co_author_email.placeholder"));
            ti
        });

        // Typing is what keeps a folded-away panel open; programmatic changes
        // resync on their own, since a field does not report them.
        for input in [&summary_editor, &description_editor] {
            cx.subscribe(input, |this: &mut Self, _, event: &TextInputEvent, cx| {
                if let TextInputEvent::Changed(_) = event {
                    this.sync_collapse(cx);
                }
            })
            .detach();
        }

        Self {
            worktree_path: None,
            head: None,
            has_conflicts: false,
            drafts: HashMap::new(),
            committing: false,
            form_scroll: ScrollHandle::new(),
            summary_editor,
            description_editor,
            amend: false,
            staged_count: 0,
            ai_state: AiState::Idle,
            ai_undo: None,
            regenerate_menu_open: false,
            focus_handle: cx.focus_handle(),
            co_authors: Vec::new(),
            adding_co_author: false,
            new_author_name,
            new_author_email,
            collapsed: false,
            fields_empty: true,
            held_open: false,
            amend_target: None,
            amend_prefill: None,
            stopped: None,
            operation_prefill: None,
            skip_hooks_override: None,
        }
    }

    /// Recompute whether the panel folds itself, telling the workspace when
    /// that changes the height it needs.
    fn sync_collapse(&mut self, cx: &mut Context<Self>) {
        let was_collapsed = self.is_collapsed();
        self.fields_empty = self.summary_editor.read(cx).is_empty()
            && self.description_editor.read(cx).is_empty()
            && self.co_authors.is_empty();
        if self.is_collapsed() != was_collapsed {
            cx.emit(CommitPanelEvent::CollapsedChanged);
        }
        cx.notify();
    }

    fn auto_collapsed(&self) -> bool {
        !self.held_open
            && auto_collapses(
                self.staged_count,
                self.amend,
                self.fields_empty,
                matches!(self.ai_state, AiState::Idle | AiState::Failed) && !self.committing,
            )
    }

    /// Whether the next commit skips the verification hooks: the panel's
    /// toggle when it was used, the setting otherwise.
    fn skip_hooks(&self, cx: &gpui::App) -> bool {
        self.skip_hooks_override.unwrap_or_else(|| {
            cx.try_global::<rgitui_settings::SettingsState>()
                .is_some_and(|state| state.settings().git.skip_commit_hooks)
        })
    }

    /// Folded to its header, by the user or on its own while there is
    /// nothing to commit, so the panel stops taking room from the detail
    /// panel above it on a clean tree.
    pub fn is_collapsed(&self) -> bool {
        self.collapsed || self.auto_collapsed()
    }

    fn toggle_collapsed(&mut self, cx: &mut Context<Self>) {
        if self.is_collapsed() {
            self.collapsed = false;
            self.held_open = true;
        } else {
            self.collapsed = true;
        }
        cx.emit(CommitPanelEvent::CollapsedChanged);
        cx.notify();
    }

    /// Open the panel if it folded itself away, as focusing it does.
    fn hold_open(&mut self, cx: &mut Context<Self>) {
        if self.held_open && !self.collapsed {
            return;
        }
        let was_collapsed = self.is_collapsed();
        self.collapsed = false;
        self.held_open = true;
        if was_collapsed {
            cx.emit(CommitPanelEvent::CollapsedChanged);
        }
        cx.notify();
    }

    pub fn set_message(&mut self, message: String, cx: &mut Context<Self>) {
        let (summary, description) = split_message(&message);
        self.summary_editor
            .update(cx, |e: &mut TextInput, cx| e.set_text(summary, cx));
        self.description_editor
            .update(cx, |e: &mut TextInput, cx| e.set_text(description, cx));
        self.co_authors.clear();
        self.adding_co_author = false;
        self.sync_collapse(cx);
    }

    /// Points the panel at the checkout in view. Each has its own draft:
    /// a message, and above all an amend, belongs to the checkout it was
    /// written for.
    pub(crate) fn set_commit_target(
        &mut self,
        worktree_path: &Path,
        head: Option<git2::Oid>,
        has_conflicts: bool,
        cx: &mut Context<Self>,
    ) {
        self.has_conflicts = has_conflicts;
        self.head = head;
        if self.worktree_path.as_deref() != Some(worktree_path) {
            let previous = self.worktree_path.replace(worktree_path.to_path_buf());
            // A panel that had no checkout yet keeps what it holds.
            if let Some(previous) = previous {
                if self.is_ai_generating() {
                    cx.emit(CommitPanelEvent::CancelAiMessage);
                }
                let draft = self.draft(cx);
                self.drafts.insert(previous, draft);
                let draft = self.drafts.remove(worktree_path).unwrap_or_default();
                self.show_draft(draft, cx);
            }
        }
        self.end_stale_amend(cx);
        self.sync_collapse(cx);
    }

    /// Switches amend off once the commit it was meant for is not the last
    /// one any more. A message the user edited stays.
    fn end_stale_amend(&mut self, cx: &mut Context<Self>) {
        // The amend itself moves HEAD.
        if !self.amend || self.committing || self.head.is_none() {
            return;
        }
        match self.amend_target {
            Some(target) if Some(target) != self.head => self.set_amend(false, cx),
            Some(_) => {}
            None => self.amend_target = self.head,
        }
    }

    fn draft(&self, cx: &Context<Self>) -> Draft {
        Draft {
            message: self.snapshot(cx),
            amend: self.amend,
            amend_target: self.amend_target,
            amend_prefill: self.amend_prefill.clone(),
            stopped: self.stopped.clone(),
            operation_prefill: self.operation_prefill.clone(),
            skip_hooks_override: self.skip_hooks_override,
            committing: self.committing,
        }
    }

    fn show_draft(&mut self, draft: Draft, cx: &mut Context<Self>) {
        let PreviousMessage {
            summary,
            description,
            co_authors,
        } = draft.message;
        self.summary_editor
            .update(cx, |e: &mut TextInput, cx| e.set_text(summary, cx));
        self.description_editor
            .update(cx, |e: &mut TextInput, cx| e.set_text(description, cx));
        self.co_authors = co_authors;
        self.adding_co_author = false;
        self.amend = draft.amend;
        self.amend_target = draft.amend_target;
        self.amend_prefill = draft.amend_prefill;
        self.stopped = draft.stopped;
        self.operation_prefill = draft.operation_prefill;
        self.skip_hooks_override = draft.skip_hooks_override;
        self.committing = draft.committing;
        self.held_open = false;
        self.reset_ai(cx);
        self.sync_collapse(cx);
    }

    /// Puts the AI controls away and gives the editors back.
    fn reset_ai(&mut self, cx: &mut Context<Self>) {
        self.ai_state = AiState::Idle;
        self.ai_undo = None;
        self.regenerate_menu_open = false;
        self.sync_read_only(cx);
    }

    /// Why a commit cannot be made right now, or `None` when it can.
    pub(crate) fn commit_blocker(&self, cx: &Context<Self>) -> Option<CommitBlocker> {
        commit_blocker(CommitReadiness {
            has_summary: !self.summary_editor.read(cx).text().trim().is_empty(),
            staged_count: self.staged_count,
            amend: self.amend,
            merging: self.is_merging(),
            has_conflicts: self.has_conflicts,
            generating: self.is_ai_generating(),
            committing: self.committing,
        })
    }

    /// Whether the next commit concludes a merge.
    fn is_merging(&self) -> bool {
        self.stopped
            .as_ref()
            .is_some_and(|stopped| stopped.state == RepoState::Merge)
    }

    /// Whether the panel is showing the checkout at `worktree_path`.
    pub(crate) fn commits_to(&self, worktree_path: &Path) -> bool {
        self.worktree_path.as_deref() == Some(worktree_path)
    }

    /// Whether a commit is being made from this panel.
    pub fn is_committing(&self) -> bool {
        self.committing
    }

    /// Emit a commit request and lock the panel until its outcome is known.
    ///
    /// Every entry point — the commit button, the Ctrl+Enter command and the
    /// banner's Continue — routes through here so they cannot disagree about
    /// the amend flag or the guards. Returns whether the request was emitted.
    pub fn request_commit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.commit_blocker(cx).is_some() {
            return false;
        }

        cx.emit(CommitPanelEvent::CommitRequested {
            message: self.message(cx),
            worktree_path: self.worktree_path.clone(),
            amend: self.amend,
            replaces: self.amend.then_some(self.amend_target).flatten(),
            skip_hooks: self.skip_hooks(cx),
        });

        self.committing = true;
        self.adding_co_author = false;
        self.reset_ai(cx);
        self.sync_collapse(cx);
        true
    }

    /// The commit requested for `worktree_path` was made, or failed. Made, its
    /// message goes; failed, everything is as it was, so a rejected hook, a
    /// GPG error or a refused amend costs the user a retry and no text.
    pub(crate) fn commit_finished(
        &mut self,
        worktree_path: &Path,
        committed: bool,
        cx: &mut Context<Self>,
    ) {
        let in_view = self
            .worktree_path
            .as_deref()
            .is_none_or(|current| current == worktree_path);
        if !in_view {
            if committed {
                self.drafts.remove(worktree_path);
            } else if let Some(draft) = self.drafts.get_mut(worktree_path) {
                draft.committing = false;
            }
            return;
        }
        self.committing = false;
        if committed {
            let stopped = self.stopped.take();
            self.show_draft(
                Draft {
                    stopped,
                    ..Draft::default()
                },
                cx,
            );
        } else {
            self.sync_read_only(cx);
            self.end_stale_amend(cx);
            self.sync_collapse(cx);
        }
    }

    /// Puts back the message of a commit that was undone, unless something
    /// else has been written since.
    pub(crate) fn restore_undone_message(
        &mut self,
        worktree_path: &Path,
        commit: &UndoneCommit,
        cx: &mut Context<Self>,
    ) {
        let (summary, body) = split_message(&commit.message);
        let (description, co_authors) = take_co_authors(&body);
        let mut draft = Draft {
            message: PreviousMessage {
                summary,
                description,
                co_authors,
            },
            amend: commit.amends.is_some(),
            amend_target: commit.amends,
            ..Draft::default()
        };
        if !self.commits_to(worktree_path) {
            let written = self.drafts.get(worktree_path);
            if written.is_none_or(|draft| draft.message.is_empty()) {
                self.drafts.insert(worktree_path.to_path_buf(), draft);
            }
            return;
        }
        // The message git prepared for a merge is not the user's.
        let untouched = self.operation_prefill.as_ref() == Some(&self.message(cx));
        if !self.committing && (self.fields_empty || untouched) {
            draft.stopped = self.stopped.take();
            self.show_draft(draft, cx);
        }
    }

    /// Tells the panel what is stopped in the checkout being committed to.
    /// Amending is off while something is. Returns whether the message git
    /// prepared for the commit is wanted, for
    /// [`Self::prefill_operation_message`]: once per step, so a message the
    /// user cleared does not come back.
    pub(crate) fn set_stopped_operation(
        &mut self,
        stopped: Option<StoppedOperation>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.stopped == stopped {
            return false;
        }
        self.stopped = stopped;
        if let Some(prefill) = self.operation_prefill.take() {
            if self.message(cx) == prefill {
                self.clear_editors(cx);
            }
        }
        if self.stopped.is_some() && self.amend {
            self.set_amend(false, cx);
        }
        self.sync_collapse(cx);
        self.stopped.is_some()
    }

    /// Fills the editors with the message git prepared for `stopped`, unless
    /// that is over or something was typed in the meantime.
    pub(crate) fn prefill_operation_message(
        &mut self,
        stopped: &StoppedOperation,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if self.stopped.as_ref() != Some(stopped) || !self.fields_empty {
            return;
        }
        self.set_message(message, cx);
        self.operation_prefill = Some(self.message(cx));
    }

    fn clear_editors(&mut self, cx: &mut Context<Self>) {
        for editor in [&self.summary_editor, &self.description_editor] {
            editor.update(cx, |e: &mut TextInput, cx| e.clear(cx));
        }
    }

    /// Switches amend on or off. Turning it on with empty editors asks the
    /// workspace for HEAD's message, as `git commit --amend` would open with;
    /// turning it off takes that message out again if it was not edited.
    fn set_amend(&mut self, amend: bool, cx: &mut Context<Self>) {
        self.amend = amend;
        self.amend_target = if amend { self.head } else { None };
        if amend {
            if self.summary_editor.read(cx).is_empty()
                && self.description_editor.read(cx).is_empty()
            {
                cx.emit(CommitPanelEvent::AmendRequested);
            }
        } else if let Some(prefill) = self.amend_prefill.take() {
            if self.message(cx) == prefill {
                self.summary_editor
                    .update(cx, |e: &mut TextInput, cx| e.clear(cx));
                self.description_editor
                    .update(cx, |e: &mut TextInput, cx| e.clear(cx));
            }
        }
        self.sync_collapse(cx);
    }

    /// Whether the next commit amends HEAD.
    pub fn is_amending(&self) -> bool {
        self.amend
    }

    /// Fills the editors with the message of the commit being amended, unless
    /// amend was switched off again or something was typed in the meantime.
    pub fn prefill_amend_message(&mut self, message: String, cx: &mut Context<Self>) {
        if !self.amend
            || !self.summary_editor.read(cx).is_empty()
            || !self.description_editor.read(cx).is_empty()
        {
            return;
        }
        let (summary, description) = split_message(&message);
        self.summary_editor
            .update(cx, |e: &mut TextInput, cx| e.set_text(summary, cx));
        self.description_editor
            .update(cx, |e: &mut TextInput, cx| e.set_text(description, cx));
        self.amend_prefill = Some(self.message(cx));
        self.sync_collapse(cx);
    }

    pub fn message(&self, cx: &Context<Self>) -> String {
        compose_message(
            self.summary_editor.read(cx).text(),
            self.description_editor.read(cx).text(),
            &self.co_authors,
        )
    }

    pub fn staged_count(&self) -> usize {
        self.staged_count
    }

    pub fn set_staged_count(&mut self, count: usize, cx: &mut Context<Self>) {
        // Unstaging the last file lets the panel fold away again.
        if count == 0 && self.staged_count > 0 {
            self.held_open = false;
        }
        self.staged_count = count;
        self.sync_collapse(cx);
    }

    pub fn is_ai_generating(&self) -> bool {
        matches!(self.ai_state, AiState::Generating { .. })
    }

    /// A generation has started for this panel.
    ///
    /// The editors go read-only for the duration, so the user cannot type a
    /// message that the response is about to silently destroy.
    pub fn begin_ai_generation(&mut self, cx: &mut Context<Self>) {
        self.ai_state = AiState::Generating { progress: None };
        self.regenerate_menu_open = false;
        self.sync_read_only(cx);
        self.sync_collapse(cx);
    }

    /// Report what the model is doing right now ("Reading diff.rs").
    pub fn set_ai_progress(&mut self, progress: Option<Message>, cx: &mut Context<Self>) {
        if let AiState::Generating { progress: slot } = &mut self.ai_state {
            *slot = progress;
            cx.notify();
        }
    }

    /// Apply a generated message, preserving anything the user had already
    /// written.
    ///
    /// The old behaviour overwrote both editors and cleared every co-author
    /// with no undo, so typing while waiting lost the work outright.
    pub fn apply_ai_message(&mut self, message: String, usage: TokenUsage, cx: &mut Context<Self>) {
        if !self.is_ai_generating() {
            // It was for a checkout that is no longer in view.
            return;
        }
        self.write_ai_message(&message, cx);
        self.ai_state = AiState::Completed { usage };
        self.sync_read_only(cx);
        self.sync_collapse(cx);
    }

    /// Offer `alternatives` to pick from. Nothing is written until one is
    /// picked.
    pub fn show_ai_alternatives(
        &mut self,
        alternatives: Vec<String>,
        usage: TokenUsage,
        cx: &mut Context<Self>,
    ) {
        if !self.is_ai_generating() {
            return;
        }
        self.ai_state = AiState::Choosing {
            alternatives,
            usage,
        };
        self.sync_read_only(cx);
        self.sync_collapse(cx);
    }

    /// Use one of the offered alternatives.
    fn pick_ai_alternative(&mut self, index: usize, cx: &mut Context<Self>) {
        let AiState::Choosing {
            alternatives,
            usage,
        } = &self.ai_state
        else {
            return;
        };
        let Some(message) = alternatives.get(index).cloned() else {
            return;
        };
        let usage = *usage;
        self.write_ai_message(&message, cx);
        self.ai_state = AiState::Completed { usage };
        self.sync_collapse(cx);
    }

    /// Write a generated message into the editors, keeping what was there
    /// for Undo.
    fn write_ai_message(&mut self, message: &str, cx: &mut Context<Self>) {
        let previous = self.snapshot(cx);

        // Undoable, so Ctrl+Z in either field also takes the generated text
        // back to what the user had written there.
        let (summary, description) = split_message(message);
        self.summary_editor
            .update(cx, |e: &mut TextInput, cx| e.set_text_undoable(summary, cx));
        self.description_editor.update(cx, |e: &mut TextInput, cx| {
            e.set_text_undoable(description, cx)
        });
        // Co-authors are the user's own attribution, never the model's to
        // remove.
        self.adding_co_author = false;

        self.ai_undo = (!previous.is_empty()).then_some(previous);
    }

    /// The generation failed.
    pub fn fail_ai_generation(&mut self, cx: &mut Context<Self>) {
        self.ai_state = AiState::Failed;
        self.sync_read_only(cx);
        self.sync_collapse(cx);
    }

    /// The user cancelled the generation.
    ///
    /// Returns to idle rather than to [`AiState::Failed`]: routing a cancel
    /// through `fail_ai_generation` left a red "AI failed — retry" control on
    /// screen after the user had done exactly what they intended.
    pub fn cancel_ai_generation(&mut self, cx: &mut Context<Self>) {
        self.ai_state = AiState::Idle;
        self.sync_read_only(cx);
        self.sync_collapse(cx);
    }

    /// Restore the message the AI replaced.
    pub fn undo_ai_message(&mut self, cx: &mut Context<Self>) {
        let Some(previous) = self.ai_undo.take() else {
            return;
        };
        self.summary_editor.update(cx, |e: &mut TextInput, cx| {
            e.set_text_undoable(previous.summary, cx)
        });
        self.description_editor.update(cx, |e: &mut TextInput, cx| {
            e.set_text_undoable(previous.description, cx)
        });
        self.co_authors = previous.co_authors;
        self.ai_state = AiState::Idle;
        self.sync_collapse(cx);
    }

    /// Dismiss the post-generation controls without changing the message.
    pub fn dismiss_ai_state(&mut self, cx: &mut Context<Self>) {
        self.ai_state = AiState::Idle;
        self.ai_undo = None;
        self.regenerate_menu_open = false;
        self.sync_collapse(cx);
    }

    fn snapshot(&self, cx: &Context<Self>) -> PreviousMessage {
        PreviousMessage {
            summary: self.summary_editor.read(cx).text().to_string(),
            description: self.description_editor.read(cx).text().to_string(),
            co_authors: self.co_authors.clone(),
        }
    }

    /// The editors cannot be typed in while an AI message is about to replace
    /// what they hold, or while it is being committed.
    fn sync_read_only(&self, cx: &mut Context<Self>) {
        let read_only = self.is_ai_generating() || self.committing;
        self.summary_editor
            .update(cx, |e: &mut TextInput, _cx| e.set_read_only(read_only));
        self.description_editor
            .update(cx, |e: &mut TextInput, _cx| e.set_read_only(read_only));
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hold_open(cx);
        self.summary_editor
            .update(cx, |e: &mut TextInput, cx| e.focus(window, cx));
    }

    pub fn is_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    /// Commits, and if the panel had focus puts it back in the summary, ready
    /// for the next message, rather than in whichever field was emptied.
    fn commit_and_refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.focus_handle.contains_focused(window, cx);
        if self.request_commit(cx) && had_focus {
            self.summary_editor
                .update(cx, |e: &mut TextInput, cx| e.focus(window, cx));
        }
    }

    /// Takes focus out of a field that has been folded away, and gives it back
    /// to the summary once the panel opens again.
    ///
    /// Committing folds the panel. Left in the hidden field, the keys pressed
    /// next would be typed there: Ctrl+Z would undo typing, not the commit.
    fn keep_focus_visible(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_collapsed() {
            let in_a_field = [&self.summary_editor, &self.description_editor]
                .iter()
                .any(|field| field.focus_handle(cx).is_focused(window));
            if in_a_field {
                self.focus_handle.focus(window, cx);
            }
        } else if self.focus_handle.is_focused(window) {
            self.summary_editor
                .update(cx, |e: &mut TextInput, cx| e.focus(window, cx));
        }
    }

    /// Enter or Down in the summary moves on to the description, as the next
    /// line of the message. Committing is Ctrl+Enter from either field, so a
    /// stray Enter never commits a half-written message.
    fn on_summary_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        if !keystroke.modifiers.modified() && matches!(keystroke.key.as_str(), "enter" | "down") {
            self.description_editor
                .update(cx, |e: &mut TextInput, cx| e.focus(window, cx));
            cx.stop_propagation();
        }
    }

    /// Tab in a text field, where it is not bound to anything, steps through
    /// the panel as it does from the buttons.
    fn on_panel_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        if event.keystroke.key != "tab" || modifiers.control || modifiers.alt || modifiers.platform
        {
            return;
        }
        cx.stop_propagation();
        if modifiers.shift {
            window.dispatch_action(Box::new(FocusPrevPanel), cx);
        } else {
            window.dispatch_action(Box::new(FocusNextPanel), cx);
        }
    }

    /// Moves to the next or previous control of the panel. Past either end
    /// the action goes on to the workspace, which moves to another panel.
    fn step_focus(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let start = window.focused(cx);
        if reverse {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        if self.focus_handle.contains_focused(window, cx) {
            return;
        }
        if let Some(start) = start {
            window.focus(&start, cx);
        }
        cx.propagate();
    }

    /// Enter in the co-author form goes to the field still empty, then adds;
    /// Escape puts the form away.
    fn on_co_author_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                let empty = [&self.new_author_name, &self.new_author_email]
                    .into_iter()
                    .find(|field| field.read(cx).text().trim().is_empty())
                    .cloned();
                match empty {
                    Some(field) => {
                        field.update(cx, |e: &mut TextInput, cx| e.focus(window, cx));
                    }
                    None => self.confirm_add_co_author(window, cx),
                }
            }
            "escape" => self.cancel_adding_co_author(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// A whole message pasted into the summary: its first line goes in the
    /// summary and the rest in the description, instead of the body being
    /// flattened into one long summary line.
    fn paste_into_summary(
        &mut self,
        _: &text_actions::Paste,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let Some((summary, body)) = split_pasted_message(&text) else {
            return;
        };
        // The fields may be read-only; their own paste refuses then, and so
        // must this one.
        if self.is_ai_generating() || self.committing {
            return;
        }
        cx.stop_propagation();
        self.summary_editor.update(cx, |e: &mut TextInput, cx| {
            e.insert_text(&summary, window, cx)
        });
        if !body.is_empty() {
            self.description_editor.update(cx, |e: &mut TextInput, cx| {
                let existing = e.text().trim().to_string();
                let merged = if existing.is_empty() {
                    body
                } else {
                    format!("{body}\n\n{existing}")
                };
                e.set_text_undoable(merged, cx);
            });
        }
        cx.notify();
    }

    /// The button always names the action; why it is unavailable is said in
    /// its tooltip rather than replacing its label.
    fn commit_button_label(&self) -> SharedString {
        match self.staged_count {
            _ if self.committing => t!("commit.committing"),
            _ if self.amend => t!("commit.amend_commit"),
            _ if self.is_merging() => t!("commit.commit_merge"),
            0 => t!("commit.commit"),
            // Says how much the click will commit.
            count => tp!("commit.commit_files", count),
        }
    }

    fn commit_button_tooltip(&self) -> SharedString {
        if self.amend {
            t!("commit.amend.tooltip")
        } else if self.is_merging() {
            t!("commit.commit_merge.tooltip")
        } else {
            t!("commit.commit.tooltip")
        }
    }

    /// Empties the form. The text can be brought back with Ctrl+Z.
    fn clear_message(&mut self, cx: &mut Context<Self>) {
        for editor in [&self.summary_editor, &self.description_editor] {
            editor.update(cx, |e: &mut TextInput, cx| e.set_text_undoable("", cx));
        }
        self.co_authors.clear();
        self.set_amend(false, cx);
    }

    /// The AI control in the panel header.
    ///
    /// Four states, and none of them is "absent": a vanishing control is
    /// worse than a disabled one, and a user who turned AI off previously saw
    /// no AI affordance at all and no route back.
    fn render_ai_control(
        &self,
        blocker: Option<AiBlocker>,
        use_tools: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = cx.colors().clone();

        match &self.ai_state {
            AiState::Generating { progress } => {
                // The tool progress line goes here, not only to the status
                // bar: "Reading diff.rs" turns an opaque spinner into a
                // legible trace of what the model is actually doing.
                let label: SharedString = match progress {
                    Some(description) => description.translated(),
                    None if use_tools => t!("commit.ai.generating_tools"),
                    None => t!("commit.ai.generating"),
                };
                div()
                    .id("ai-generating")
                    .h_flex()
                    .min_w_0()
                    .h(rgitui_theme::rems_from_px(22.))
                    .pl(px(8.))
                    .pr(px(2.))
                    .rounded_small()
                    .bg(colors.ghost_element_selected)
                    .gap(px(4.))
                    // Which model is running, so a slow answer can be put
                    // down to the one the user picked.
                    .when_some(ai_model_label(cx), |el, model| {
                        el.tooltip(Tooltip::text(model))
                    })
                    .child(
                        Icon::new(IconName::Sparkle)
                            .size(IconSize::XSmall)
                            .color(Color::Accent),
                    )
                    .child(
                        div().min_w_0().child(
                            Label::new(label)
                                .size(LabelSize::XSmall)
                                .color(Color::Accent)
                                .truncate(),
                        ),
                    )
                    // Required, not decorative: with tools on a generation
                    // runs 30s or more, and there was previously no way to
                    // stop one short of restarting the app.
                    .child(
                        IconButton::new("ai-cancel", IconName::X)
                            .size(ButtonSize::Compact)
                            .color(Color::Muted)
                            .tooltip(t!("commit.ai.stop.tooltip"))
                            .on_click(cx.listener(|_this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                cx.emit(CommitPanelEvent::CancelAiMessage);
                            })),
                    )
                    .into_any_element()
            }

            AiState::Completed { usage } => self.render_post_generation_controls(*usage, cx),

            AiState::Choosing { .. } => self.render_choosing_controls(cx),

            AiState::Failed => div()
                .h_flex()
                .flex_shrink_0()
                .gap(px(4.))
                .items_center()
                .child(
                    // A dismissed toast leaves no trace of why the field is
                    // still empty, so the panel keeps the marker.
                    rgitui_ui::Icon::new(IconName::AlertTriangle)
                        .size(rgitui_ui::IconSize::XSmall)
                        .color(Color::Error),
                )
                .child(
                    Button::new("ai-retry", t!("commit.ai.failed_retry"))
                        .icon(IconName::Refresh)
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Outlined)
                        .color(Color::Error)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.ai_state = AiState::Idle;
                            cx.emit(CommitPanelEvent::GenerateAiMessage);
                        })),
                )
                .into_any_element(),

            AiState::Idle => self.render_ai_trigger(blocker, cx),
        }
    }

    /// The idle AI button, carrying its own reason when it cannot be used.
    fn render_ai_trigger(
        &self,
        blocker: Option<AiBlocker>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let summary_present = !self.summary_editor.read(cx).is_empty();
        // Short in every state; why it cannot run is in the tooltip.
        let label = if blocker.is_none() && summary_present {
            // Say plainly that this will replace what is already written.
            t!("commit.ai.rewrite")
        } else {
            t!("commit.ai.button")
        };
        let model = ai_model_label(cx);

        let mut button = Button::new("ai-btn", label)
            .icon(IconName::Sparkle)
            .size(ButtonSize::Compact)
            .style(ButtonStyle::Outlined)
            .color(Color::Accent)
            // Disabled buttons are dropped from the tab order, so anything
            // that stays disabled becomes unreachable without a mouse. Only
            // the self-correcting case does.
            .disabled(self.committing || blocker.is_some_and(|blocker| !blocker.is_actionable()));

        button = match (blocker, model) {
            (Some(blocker), Some(model)) if blocker != AiBlocker::Disabled => button.tooltip(
                SharedString::from(format!("{}\n{model}", blocker.tooltip())),
            ),
            (Some(blocker), _) => button.tooltip(blocker.tooltip()),
            // Surface the shortcut. It was registered all along and never
            // shown, so the fastest path to the feature was invisible.
            (None, model) => button.tooltip_fn(crate::keymap::command_tooltip(
                match model {
                    Some(model) => {
                        SharedString::from(format!("{}\n{model}", t!("commit.ai.generate.tooltip")))
                    }
                    None => t!("commit.ai.generate.tooltip"),
                },
                crate::CommandId::AiMessage,
            )),
        };

        button
            .on_click(cx.listener(move |_this, _: &ClickEvent, _, cx| {
                match blocker {
                    // The fix is one click away; take the user to it rather
                    // than rendering a dead end.
                    Some(AiBlocker::Disabled) | Some(AiBlocker::NoApiKey) => {
                        cx.emit(CommitPanelEvent::OpenAiSettings)
                    }
                    Some(AiBlocker::NothingStaged) => {}
                    None => cx.emit(CommitPanelEvent::GenerateAiMessage),
                }
            }))
            .into_any_element()
    }

    /// Regenerate (with an optional style override) and Undo, offered right
    /// where dissatisfaction happens rather than in a settings page in another
    /// window.
    fn render_post_generation_controls(
        &self,
        usage: TokenUsage,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = cx.colors().clone();
        let mut row = div()
            .h_flex()
            .flex_shrink_0()
            .gap(px(4.))
            .items_center()
            .when_some(usage_label(usage), |el, usage| {
                el.child(
                    Label::new(usage)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .single_line(),
                )
            })
            .child(
                Button::new("ai-regenerate", t!("commit.ai.regenerate"))
                    .icon(IconName::Refresh)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Outlined)
                    .color(Color::Accent)
                    .on_click(cx.listener(|_this, _: &ClickEvent, _, cx| {
                        cx.emit(CommitPanelEvent::RegenerateAiMessage { style: None });
                    })),
            )
            .child(
                IconButton::new("ai-regenerate-menu", IconName::ChevronDown)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip(t!("commit.ai.regenerate_style.tooltip"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.regenerate_menu_open = !this.regenerate_menu_open;
                        cx.notify();
                    })),
            );

        if self.ai_undo.is_some() {
            row = row.child(
                Button::new("ai-undo", t!("commit.ai.undo"))
                    .icon(IconName::Undo)
                    .size(ButtonSize::Compact)
                    .style(ButtonStyle::Subtle)
                    .color(Color::Muted)
                    .tooltip(t!("commit.ai.undo.tooltip"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.undo_ai_message(cx);
                    })),
            );
        }

        row = row.child(
            IconButton::new("ai-dismiss", IconName::X)
                .size(ButtonSize::Compact)
                .color(Color::Muted)
                .tooltip(t!("common.dismiss"))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.dismiss_ai_state(cx);
                })),
        );

        if !self.regenerate_menu_open {
            return row.into_any_element();
        }

        let mut menu = div()
            .flex()
            .flex_col()
            .min_w(px(150.))
            .py(px(4.))
            .elevation_2(cx);

        let menu_item = |id: ElementId, label: SharedString| {
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .h(rgitui_theme::rems_from_px(26.))
                .mx(px(4.))
                .px(px(8.))
                .rounded_medium()
                .cursor_pointer()
                .hover(|s| s.bg(colors.ghost_element_hover))
                .child(
                    Label::new(label)
                        .size(LabelSize::XSmall)
                        .color(Color::Default),
                )
        };

        menu = menu.child(
            menu_item("ai-suggest-3".into(), t!("commit.ai.suggest_three")).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.regenerate_menu_open = false;
                    cx.emit(CommitPanelEvent::SuggestAiAlternatives);
                },
            )),
        );
        for style in CommitStyle::ALL {
            let style = *style;
            menu = menu.child(
                menu_item(
                    ElementId::Name(format!("ai-style-{}", style.id()).into()),
                    t!("commit.ai.regenerate_as", style = style.name()),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.regenerate_menu_open = false;
                    cx.emit(CommitPanelEvent::RegenerateAiMessage { style: Some(style) });
                })),
            );
        }

        div()
            .relative()
            .child(row)
            .child(gpui::deferred(
                gpui::anchored()
                    .snap_to_window_with_margin(px(8.))
                    .child(div().absolute().top(px(26.)).right(px(0.)).child(menu)),
            ))
            .into_any_element()
    }

    /// The header while suggestions wait to be picked: what they cost, and
    /// a way to put them away.
    fn render_choosing_controls(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let usage = match &self.ai_state {
            AiState::Choosing { usage, .. } => *usage,
            _ => TokenUsage::default(),
        };
        div()
            .h_flex()
            .flex_shrink_0()
            .gap(px(4.))
            .when_some(usage_label(usage), |el, usage| {
                el.child(
                    Label::new(usage)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .single_line(),
                )
            })
            .child(
                IconButton::new("ai-dismiss-suggestions", IconName::X)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip(t!("common.dismiss"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.dismiss_ai_state(cx);
                    })),
            )
            .into_any_element()
    }

    /// The suggestions to choose from, at the top of the form: one row each,
    /// subject first, the start of the body under it.
    fn render_alternatives(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let AiState::Choosing { alternatives, .. } = &self.ai_state else {
            return None;
        };
        let colors = cx.colors().clone();
        let mut list = div().v_flex().gap_1().w_full().flex_shrink_0().child(
            Label::new(t!("commit.ai.pick_one"))
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        );
        for (index, message) in alternatives.iter().enumerate() {
            let (subject, body) = split_message(message);
            let body_preview = body.lines().find(|line| !line.trim().is_empty());
            list = list.child(
                div()
                    .id(ElementId::NamedInteger(
                        "ai-alternative".into(),
                        index as u64,
                    ))
                    .v_flex()
                    .items_start()
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .rounded_medium()
                    .border_1()
                    .border_color(colors.border_variant)
                    .cursor_pointer()
                    .tab_index(0)
                    .hover(|s| s.bg(colors.ghost_element_hover))
                    .focus_visible({
                        let focus = colors.border_focused;
                        move |s| s.border_color(focus)
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.pick_ai_alternative(index, cx);
                    }))
                    .child(
                        div().w_full().min_w_0().child(
                            Label::new(SharedString::from(subject))
                                .size(LabelSize::Small)
                                .truncate(),
                        ),
                    )
                    .when_some(body_preview, |el, line| {
                        el.child(
                            div().w_full().min_w_0().child(
                                Label::new(SharedString::from(line.trim().to_string()))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                        )
                    }),
            );
        }
        Some(list.into_any_element())
    }

    fn start_adding_co_author(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding_co_author = true;
        self.new_author_name
            .update(cx, |e: &mut TextInput, cx| e.clear(cx));
        self.new_author_email
            .update(cx, |e: &mut TextInput, cx| e.clear(cx));
        // The form opened to be typed into.
        self.new_author_name
            .update(cx, |e: &mut TextInput, cx| e.focus(window, cx));
        // It opens at the end of the form, which may be out of view.
        self.form_scroll.scroll_to_bottom();
        cx.notify();
    }

    fn co_author_form_complete(&self, cx: &Context<Self>) -> bool {
        !self.new_author_name.read(cx).text().trim().is_empty()
            && !self.new_author_email.read(cx).text().trim().is_empty()
    }

    fn cancel_adding_co_author(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_co_author_form(window, cx);
        cx.notify();
    }

    fn confirm_add_co_author(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_author_name.read(cx).text().trim().to_string();
        let email = self.new_author_email.read(cx).text().trim().to_string();
        if !name.is_empty() && !email.is_empty() {
            self.co_authors.push(CoAuthor { name, email });
            self.close_co_author_form(window, cx);
            self.sync_collapse(cx);
        }
    }

    /// The form goes away with whatever had focus in it, so focus goes back
    /// to the message.
    fn close_co_author_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding_co_author = false;
        self.description_editor
            .update(cx, |e: &mut TextInput, cx| e.focus(window, cx));
    }

    fn remove_co_author(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.co_authors.len() {
            self.co_authors.remove(index);
            self.sync_collapse(cx);
        }
    }
}

/// The summary's length counter against the subject limit chosen in Settings.
///
/// With a 50-character limit it counts against 50 while within it, then
/// warns up to the 72 git tools cut off at; with a 72-character limit the
/// count is against 72 throughout.
fn summary_counter(len: usize, limit: usize) -> (SharedString, Color) {
    if len > 72 {
        (format!("{len}/72").into(), Color::Error)
    } else if len > limit {
        (format!("{len}/72").into(), Color::Warning)
    } else {
        (format!("{len}/{limit}").into(), Color::Muted)
    }
}

/// The subject limit from Settings, 72 when there is no settings state.
fn subject_limit(cx: &gpui::App) -> usize {
    cx.try_global::<rgitui_settings::SettingsState>()
        .map(|state| state.settings().ai.message.sanitized().subject_limit)
        .unwrap_or(72)
}

impl Render for CommitPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.keep_focus_visible(window, cx);
        let colors = cx.colors().clone();
        let summary_empty = self.summary_editor.read(cx).is_empty();
        let description_empty = self.description_editor.read(cx).is_empty();
        let has_message = !summary_empty || !description_empty || !self.co_authors.is_empty();
        let blocker_to_commit = self.commit_blocker(cx);
        let committing = self.committing;
        // The last commit is not part of the operation, and an amend would
        // fold what is staged for it into that.
        let amend_blocked = self.stopped.is_some();
        let summary_len = self.summary_editor.read(cx).text().chars().count();
        let description_len = self.description_editor.read(cx).text().chars().count();
        let description_lines = if description_len == 0 {
            0
        } else {
            self.description_editor.read(cx).text().lines().count()
        };

        let staged_label = if self.staged_count > 0 {
            tp!("commit.staged_files", self.staged_count)
        } else {
            t!("commit.staged_none")
        };

        let (char_count_label, char_count_color) = summary_counter(summary_len, subject_limit(cx));

        let long_lines = long_body_lines(self.description_editor.read(cx).text());
        let desc_count_color = if long_lines > 0 {
            Color::Warning
        } else {
            Color::Muted
        };
        let desc_count_label = if long_lines > 0 {
            tp!("commit.description.long_lines", long_lines)
        } else if description_len > 0 {
            t!(
                "commit.description_count",
                chars = tp!("commit.description_chars", description_len),
                lines = tp!("commit.description_lines", description_lines)
            )
        } else {
            SharedString::default()
        };

        let commit_label = self.commit_button_label();
        let collapsed = self.is_collapsed();

        // `has_ai_api_key()` reads the cached flag. The old
        // `ai_api_key().is_some()` deep-cloned the AI key, the HTTPS token and
        // every git provider token into fresh heap strings on every frame —
        // ~120 copies a second of every secret the app holds, dropped without
        // zeroization — purely to evaluate `.is_some()`.
        let ai_settings = cx
            .try_global::<rgitui_settings::SettingsState>()
            .map(|s| {
                let settings = s.settings();
                (
                    settings.ai.enabled,
                    // A custom endpoint may be a keyless local service, so a
                    // stored key is not the only way to be configured.
                    rgitui_ai::ai_credentials_ready(&settings.ai, s.has_ai_api_key()),
                    settings.ai.use_tools,
                )
            })
            .unwrap_or((false, false, false));
        let (ai_enabled, has_api_key, ai_use_tools) = ai_settings;
        let blocker = ai_blocker(ai_enabled, has_api_key, self.staged_count, self.amend);
        // Built before the tree so it can take `&mut Context` without
        // conflicting with the immutable borrows the layout holds.
        let ai_control = (!collapsed).then(|| self.render_ai_control(blocker, ai_use_tools, cx));
        let alternatives = self.render_alternatives(cx);

        let field_label = |text: SharedString| Label::new(text).caption().color(Color::Muted);

        let skip_hooks = self.skip_hooks(cx);
        let toggles = div()
            .h_flex()
            .flex_wrap()
            .gap_x_3()
            .gap_y_0p5()
            .child(self.render_toggle(
                "amend-toggle",
                t!("commit.amend"),
                self.amend,
                amend_blocked || committing,
                if amend_blocked {
                    t!("commit.amend.blocked.tooltip")
                } else {
                    t!("commit.amend.tooltip")
                },
                |this, cx| {
                    let amend = !this.amend;
                    this.set_amend(amend, cx);
                },
                cx,
            ))
            .child(self.render_toggle(
                "skip-hooks-toggle",
                t!("commit.skip_hooks"),
                skip_hooks,
                committing,
                t!("commit.skip_hooks.tooltip"),
                move |this, cx| {
                    this.skip_hooks_override = Some(!skip_hooks);
                    cx.notify();
                },
                cx,
            ));
        let commit_button = Button::new("commit-btn", commit_label)
            .icon(IconName::GitCommit)
            .style(ButtonStyle::Primary)
            .size(ButtonSize::Default)
            .full_width()
            .disabled(blocker_to_commit.is_some())
            .map(|button| match blocker_to_commit {
                Some(blocker) => button.tooltip(blocker.tooltip()),
                None => button.tooltip_fn(crate::keymap::command_tooltip(
                    self.commit_button_tooltip(),
                    crate::CommandId::Commit,
                )),
            })
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.commit_and_refocus(window, cx);
            }));

        div()
            .id("commit-panel")
            .track_focus(&self.focus_handle)
            // Ctrl+Enter from either field. Handled here rather than only by
            // the workspace so focus can go back to the summary.
            .on_action(cx.listener(|this, _: &Commit, window, cx| {
                this.commit_and_refocus(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusNextPanel, window, cx| {
                this.step_focus(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusPrevPanel, window, cx| {
                this.step_focus(true, window, cx);
            }))
            .on_key_down(cx.listener(Self::on_panel_key_down))
            .v_flex()
            .size_full()
            .overflow_hidden()
            .bg(colors.panel_background)
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .h(rgitui_theme::rems_from_px(COMMIT_PANEL_HEADER_HEIGHT))
                    .pl_1()
                    .pr_2()
                    .gap_2()
                    .flex_shrink_0()
                    .bg(colors.toolbar_background)
                    .border_b_1()
                    .border_color(colors.border_variant)
                    // Disclosure and title keep their size. What is staged —
                    // plain text, not another pill — gives way first, then
                    // the AI control's progress line.
                    .child(
                        div()
                            .h_flex()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                IconButton::new(
                                    "toggle-commit-panel",
                                    if collapsed {
                                        IconName::ChevronUp
                                    } else {
                                        IconName::ChevronDown
                                    },
                                )
                                .size(ButtonSize::Compact)
                                .color(Color::Muted)
                                .tooltip(if collapsed {
                                    t!("commit.expand_commit.tooltip")
                                } else {
                                    t!("commit.collapse_commit.tooltip")
                                })
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_collapsed(cx);
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .id("commit-panel-title")
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.toggle_collapsed(cx);
                                    }))
                                    .child(Label::new(t!("commit.commit")).title()),
                            ),
                    )
                    .child(
                        div()
                            .id("commit-panel-staged")
                            .flex_1()
                            .min_w_0()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.toggle_collapsed(cx);
                            }))
                            .child(
                                Label::new(staged_label)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                    )
                    .when_some(ai_control, |el, control| {
                        el.child(div().flex().min_w_0().child(control))
                    }),
            )
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_h(px(120.))
                    .when(collapsed, |el| el.h(px(0.)).min_h(px(0.)))
                    .overflow_hidden()
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id("commit-scroll-area")
                                    .track_scroll(&self.form_scroll)
                                    .overflow_y_scroll()
                                    .v_flex()
                                    .flex_1()
                                    .min_h_0()
                                    .px_3()
                                    .pt_2()
                                    .pb_1p5()
                                    .gap_3()
                                    .when_some(alternatives, |el, list| el.child(list))
                                    .child(
                                        div()
                                            .v_flex()
                                            .gap_1()
                                            .flex_shrink_0()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .h(rgitui_theme::rems_from_px(20.))
                                                    .gap_1()
                                                    .child(field_label(t!("commit.summary")))
                                                    .child(div().flex_1())
                                                    .when(has_message && !committing, |el| {
                                                        el.child(
                                                            IconButton::new(
                                                                "clear-btn",
                                                                IconName::Trash,
                                                            )
                                                            .size(ButtonSize::Compact)
                                                            .color(Color::Muted)
                                                            .tooltip(t!("commit.clear.tooltip"))
                                                            .on_click(cx.listener(
                                                                |this, _: &ClickEvent, _, cx| {
                                                                    cx.stop_propagation();
                                                                    this.clear_message(cx);
                                                                },
                                                            )),
                                                        )
                                                    })
                                                    .when(!summary_empty, |el| {
                                                        el.child(
                                                            div()
                                                                .id("summary-length")
                                                                .tooltip(Tooltip::text(t!(
                                                                    "commit.summary.length.tooltip"
                                                                )))
                                                                .child(
                                                                    Label::new(char_count_label)
                                                                        .size(LabelSize::XSmall)
                                                                        .color(char_count_color)
                                                                        .single_line(),
                                                                ),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .on_key_down(
                                                        cx.listener(Self::on_summary_key_down),
                                                    )
                                                    .capture_action(
                                                        cx.listener(Self::paste_into_summary),
                                                    )
                                                    .child(self.summary_editor.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .v_flex()
                                            .gap_1()
                                            .flex_shrink_0()
                                            .min_h(px(50.))
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .child(field_label(t!("common.description")))
                                                    .child(div().flex_1())
                                                    .when(description_len > 0, |el| {
                                                        el.child(
                                                            Label::new(desc_count_label)
                                                                .size(LabelSize::XSmall)
                                                                .color(desc_count_color),
                                                        )
                                                    }),
                                            )
                                            .child(self.description_editor.clone()),
                                    )
                                    .child(self.render_co_authors(cx)),
                            )
                            .child(
                                Scrollbar::vertical("commit-form-scroll", self.form_scroll.clone())
                                    .overlay(),
                            ),
                    )
                    // Pinned under the form: never scrolls away.
                    .child(
                        div()
                            .v_flex()
                            .items_stretch()
                            .w_full()
                            .gap_1p5()
                            .flex_shrink_0()
                            .px_3()
                            .pt_1p5()
                            .pb_2()
                            .border_t_1()
                            .border_color(colors.border_variant)
                            .child(toggles)
                            .child(commit_button),
                    ),
            )
    }
}

impl CommitPanel {
    /// A checkbox with its label, toggled by a click on either and, once
    /// reached with Tab, by Space or Enter.
    #[allow(clippy::too_many_arguments)]
    fn render_toggle(
        &self,
        id: &'static str,
        label: SharedString,
        checked: bool,
        disabled: bool,
        tooltip: SharedString,
        toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focus = cx.colors().border_focused;
        let state = if checked {
            CheckState::Checked
        } else {
            CheckState::Unchecked
        };
        div()
            .id(id)
            .h_flex()
            .flex_shrink_0()
            .gap_1p5()
            .pr_1()
            .py_0p5()
            .rounded_small()
            .border_1()
            .border_color(gpui::transparent_black())
            .tooltip(Tooltip::text(tooltip))
            .when(!disabled, |el| {
                el.tab_index(0)
                    .cursor_pointer()
                    .focus_visible(move |s| s.border_color(focus))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        toggle(this, cx);
                    }))
            })
            .child(Checkbox::new((id, 1usize), state).disabled(disabled))
            .child(Label::new(label).caption().color(if disabled {
                Color::Disabled
            } else {
                Color::Default
            }))
    }

    /// The co-authors section: its header with an Add button, one row per
    /// co-author, and the inline form while one is being added.
    fn render_co_authors(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let colors = cx.colors().clone();
        let mut section = div().v_flex().gap_1().w_full().flex_shrink_0().child(
            div()
                .h_flex()
                .w_full()
                .h_6()
                .child(
                    Label::new(t!("commit.co_authors"))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .child(div().flex_1())
                // The form has its own Cancel, so the header button only
                // ever means "add".
                .when(!self.adding_co_author && !self.committing, |el| {
                    el.child(
                        Button::new("add-co-author-btn", t!("commit.co_author.add"))
                            .icon(IconName::Plus)
                            .size(ButtonSize::Compact)
                            .style(ButtonStyle::Subtle)
                            .color(Color::Muted)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.start_adding_co_author(window, cx);
                            })),
                    )
                }),
        );

        for (index, co_author) in self.co_authors.iter().enumerate() {
            section = section.child(
                div()
                    .h_flex()
                    .gap_1p5()
                    .min_w_0()
                    .child(
                        Icon::new(IconName::User)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(co_author.trailer_identity())
                                .size(LabelSize::XSmall)
                                .truncate(),
                        ),
                    )
                    .child(
                        IconButton::new(
                            ElementId::NamedInteger("remove-co-author".into(), index as u64),
                            IconName::X,
                        )
                        .disabled(self.committing)
                        .size(ButtonSize::Compact)
                        .color(Color::Muted)
                        .tooltip(t!("commit.co_author.remove.tooltip"))
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.remove_co_author(index, cx);
                            },
                        )),
                    ),
            );
        }

        if self.adding_co_author {
            section = section.child(
                div()
                    .v_flex()
                    .gap_2()
                    .p_2()
                    .rounded_medium()
                    .border_1()
                    .border_color(colors.border_variant)
                    .on_key_down(cx.listener(Self::on_co_author_key_down))
                    .child(self.new_author_name.clone())
                    .child(self.new_author_email.clone())
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .justify_end()
                            .child(
                                Button::new("cancel-co-author-btn", t!("common.cancel"))
                                    .size(ButtonSize::Compact)
                                    .style(ButtonStyle::Subtle)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.cancel_adding_co_author(window, cx);
                                    })),
                            )
                            .child(
                                Button::new(
                                    "confirm-co-author-btn",
                                    t!("commit.co_author.confirm"),
                                )
                                .size(ButtonSize::Compact)
                                .style(ButtonStyle::Filled)
                                .disabled(!self.co_author_form_complete(cx))
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| {
                                        this.confirm_add_co_author(window, cx);
                                    },
                                )),
                            ),
                    ),
            );
        }

        section.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_panel_uses_only_header_height() {
        let rem = px(rgitui_theme::typography::BASE_REM_PX);
        assert_eq!(commit_panel_height(420.0, true, rem), 34.0);
        assert_eq!(commit_panel_height(420.0, false, rem), 420.0);
    }

    #[test]
    fn collapsed_header_grows_with_the_ui_font() {
        let rem = px(rgitui_theme::typography::BASE_REM_PX * 20. / 14.);
        let collapsed = commit_panel_height(420.0, true, rem);
        assert!((collapsed - 34.0 * 20. / 14.).abs() < 0.01, "{collapsed}");
        assert_eq!(commit_panel_height(420.0, false, rem), 420.0);
    }

    // ── the shared AI guard ───────────────────────────────────────

    /// The one predicate the button, Ctrl+G and the command palette all share.
    /// Only the button used to check `enabled` and `has_api_key`, so Ctrl+G
    /// with AI turned off still fired a full request and spent tokens.
    #[test]
    fn generation_is_allowed_only_when_everything_is_in_place() {
        assert_eq!(ai_blocker(true, true, 3, false), None);
    }

    #[test]
    fn each_missing_precondition_is_reported_in_priority_order() {
        // Disabled outranks everything: with AI off, "add a key" would be the
        // wrong instruction.
        assert_eq!(
            ai_blocker(false, false, 0, false),
            Some(AiBlocker::Disabled)
        );
        assert_eq!(ai_blocker(false, true, 3, false), Some(AiBlocker::Disabled));
        assert_eq!(ai_blocker(true, false, 3, false), Some(AiBlocker::NoApiKey));
        assert_eq!(
            ai_blocker(true, true, 0, false),
            Some(AiBlocker::NothingStaged)
        );
    }

    /// Rewording HEAD stages nothing, and used to be refused with "Stage
    /// files to use AI".
    #[test]
    fn amending_with_nothing_staged_may_use_ai() {
        assert_eq!(ai_blocker(true, true, 0, true), None);
        assert_eq!(ai_blocker(true, false, 0, true), Some(AiBlocker::NoApiKey));
    }

    // ── folding away on a clean tree ──────────────────────────────

    #[test]
    fn the_panel_folds_only_when_there_is_nothing_to_commit_or_keep() {
        assert!(auto_collapses(0, false, true, true));
        assert!(!auto_collapses(1, false, true, true), "something staged");
        assert!(!auto_collapses(0, true, true, true), "amending");
        assert!(!auto_collapses(0, false, false, true), "a message written");
        assert!(!auto_collapses(0, false, true, false), "AI at work");
    }

    #[test]
    fn usage_is_shown_only_when_the_provider_reported_some() {
        assert_eq!(usage_label(TokenUsage::default()), None);
        assert_eq!(
            usage_label(TokenUsage {
                input: 1_200,
                output: 180
            })
            .as_deref(),
            Some("1.2k in / 180 out")
        );
    }

    /// Never render a dead end when the fix is one click away — and disabled
    /// buttons drop out of the tab order, so anything left disabled becomes
    /// unreachable without a mouse.
    #[test]
    fn only_the_self_correcting_blocker_actually_disables_the_button() {
        assert!(AiBlocker::Disabled.is_actionable());
        assert!(AiBlocker::NoApiKey.is_actionable());
        assert!(!AiBlocker::NothingStaged.is_actionable());
    }

    #[test]
    fn every_blocker_states_its_reason_in_the_tooltip() {
        for blocker in [
            AiBlocker::Disabled,
            AiBlocker::NoApiKey,
            AiBlocker::NothingStaged,
        ] {
            assert!(!blocker.tooltip().is_empty());
        }
    }

    // ── commit readiness ──────────────────────────────────────────

    /// A summary with one file staged.
    fn ready() -> CommitReadiness {
        CommitReadiness {
            has_summary: true,
            staged_count: 1,
            ..Default::default()
        }
    }

    #[test]
    fn a_commit_needs_a_summary_and_something_staged() {
        assert_eq!(commit_blocker(ready()), None);
        assert_eq!(
            commit_blocker(CommitReadiness {
                has_summary: false,
                ..ready()
            }),
            Some(CommitBlocker::NoSummary)
        );
        assert_eq!(
            commit_blocker(CommitReadiness {
                staged_count: 0,
                ..ready()
            }),
            Some(CommitBlocker::NothingStaged)
        );
    }

    /// Rewording the last commit stages nothing, and a merge may be resolved
    /// to exactly what was there.
    #[test]
    fn an_amend_or_a_merge_needs_nothing_staged() {
        for (amend, merging) in [(true, false), (false, true)] {
            let ready = CommitReadiness {
                staged_count: 0,
                amend,
                merging,
                ..ready()
            };
            assert_eq!(commit_blocker(ready), None);
            assert_eq!(
                commit_blocker(CommitReadiness {
                    has_summary: false,
                    ..ready
                }),
                Some(CommitBlocker::NoSummary)
            );
        }
    }

    #[test]
    fn nothing_is_committed_over_conflicts_or_a_message_on_its_way() {
        for (blocked, blocker) in [
            (
                CommitReadiness {
                    has_conflicts: true,
                    merging: true,
                    ..ready()
                },
                CommitBlocker::Conflicts,
            ),
            (
                CommitReadiness {
                    generating: true,
                    ..ready()
                },
                CommitBlocker::Generating,
            ),
            (
                CommitReadiness {
                    committing: true,
                    ..ready()
                },
                CommitBlocker::Committing,
            ),
        ] {
            assert_eq!(commit_blocker(blocked), Some(blocker));
        }
    }

    #[test]
    fn with_a_50_limit_the_counter_warns_past_50_and_errs_past_72() {
        assert_eq!(summary_counter(50, 50), ("50/50".into(), Color::Muted));
        assert_eq!(summary_counter(51, 50), ("51/72".into(), Color::Warning));
        assert_eq!(summary_counter(72, 50), ("72/72".into(), Color::Warning));
        assert_eq!(summary_counter(73, 50), ("73/72".into(), Color::Error));
    }

    #[test]
    fn with_a_72_limit_the_counter_is_quiet_until_72() {
        assert_eq!(summary_counter(60, 72), ("60/72".into(), Color::Muted));
        assert_eq!(summary_counter(73, 72), ("73/72".into(), Color::Error));
    }

    #[test]
    fn body_lines_past_72_characters_are_counted() {
        assert_eq!(long_body_lines(""), 0);
        assert_eq!(long_body_lines(&"x".repeat(72)), 0);
        let body = format!("{}\nshort\n{}", "y".repeat(73), "é".repeat(80));
        assert_eq!(long_body_lines(&body), 2);
    }

    #[test]
    fn a_pasted_message_splits_into_summary_and_body() {
        assert_eq!(split_pasted_message("fix: one line"), None);
        assert_eq!(split_pasted_message("fix: one line\n"), None);
        assert_eq!(
            split_pasted_message("fix: caret\r\n\r\nPlace it by grapheme.\r\nTested.\r\n"),
            Some((
                "fix: caret".to_string(),
                "Place it by grapheme.\nTested.".to_string()
            ))
        );
        assert_eq!(
            split_pasted_message("\n\nfeat: x\nbody"),
            Some(("feat: x".to_string(), "body".to_string()))
        );
    }

    // ── message splitting ─────────────────────────────────────────

    #[test]
    fn a_single_line_message_is_all_summary() {
        assert_eq!(
            split_message("feat: do the thing"),
            ("feat: do the thing".to_string(), String::new())
        );
    }

    #[test]
    fn a_body_is_separated_from_the_summary_and_trimmed() {
        assert_eq!(
            split_message(
                "feat: do it

Because reasons.
"
            ),
            ("feat: do it".to_string(), "Because reasons.".to_string())
        );
    }

    #[test]
    fn an_empty_message_splits_into_two_empty_halves() {
        assert_eq!(split_message(""), (String::new(), String::new()));
        assert_eq!(split_message("   "), (String::new(), String::new()));
    }

    // ── the AI overwrite snapshot ─────────────────────────────────

    /// Typing while a generation ran used to lose the work outright: both
    /// editors were overwritten and every co-author cleared, with no undo.
    #[test]
    fn a_snapshot_with_any_content_is_worth_restoring() {
        let empty = PreviousMessage::default();
        assert!(empty.is_empty());

        let with_summary = PreviousMessage {
            summary: "wip".into(),
            ..PreviousMessage::default()
        };
        assert!(!with_summary.is_empty());

        let with_co_author = PreviousMessage {
            co_authors: vec![CoAuthor {
                name: "Jane Doe".into(),
                email: "jane@example.org".into(),
            }],
            ..PreviousMessage::default()
        };
        assert!(!with_co_author.is_empty());
    }

    #[test]
    fn whitespace_alone_is_not_worth_restoring() {
        let blank = PreviousMessage {
            summary: "  ".into(),
            description: "
"
            .into(),
            ..PreviousMessage::default()
        };
        assert!(blank.is_empty());
    }
}

/// Drives a real `CommitPanel` in a headless window through an operation that
/// stops and is concluded.
#[cfg(test)]
mod stopped_operation_tests {
    use super::*;
    use rgitui_test_support::ViewTest;

    fn panel() -> ViewTest<CommitPanel> {
        ViewTest::open(|_, cx| {
            rgitui_settings::init_test(cx);
            CommitPanel::new(cx)
        })
    }

    fn stopped(state: RepoState, head: u8) -> StoppedOperation {
        StoppedOperation {
            worktree_path: "/repo".into(),
            state,
            head: git2::Oid::from_bytes(&[head; 20]).ok(),
        }
    }

    /// Reports `operation`, answering with `message` if one is asked for, and
    /// returns what the panel then holds.
    fn report(
        host: &mut ViewTest<CommitPanel>,
        operation: Option<StoppedOperation>,
        message: &str,
    ) -> String {
        host.update(|panel, _, cx| {
            if panel.set_stopped_operation(operation.clone(), cx) {
                let operation = operation.expect("a message is asked for only while stopped");
                panel.prefill_operation_message(&operation, message.into(), cx);
            }
            panel.message(cx)
        })
    }

    fn write(host: &mut ViewTest<CommitPanel>, text: &str) {
        host.update(|panel, _, cx| panel.set_message(text.into(), cx));
    }

    #[test]
    fn an_empty_panel_gets_the_message_git_prepared_until_the_operation_is_over() {
        let mut host = panel();
        let merge = Some(stopped(RepoState::Merge, 1));
        let message = report(&mut host, merge.clone(), "Merge branch 'topic'\n");
        assert_eq!(message, "Merge branch 'topic'");
        assert!(host.read(|panel, _| !panel.is_collapsed()));
        assert_eq!(report(&mut host, None, ""), "");
    }

    #[test]
    fn what_the_user_wrote_is_neither_replaced_nor_taken_away() {
        let mut host = panel();
        write(&mut host, "mine");
        let pick = stopped(RepoState::CherryPick, 1);
        assert_eq!(report(&mut host, Some(pick.clone()), "theirs"), "mine");

        write(&mut host, "");
        assert_eq!(
            report(&mut host, Some(pick), "theirs"),
            "",
            "a message cleared by hand does not come back"
        );

        let next = stopped(RepoState::CherryPick, 2);
        assert_eq!(
            report(&mut host, Some(next), "the next one"),
            "the next one"
        );
        write(&mut host, "the next one, adapted");
        assert_eq!(report(&mut host, None, ""), "the next one, adapted");
    }

    #[test]
    fn a_message_that_arrives_too_late_is_dropped() {
        let mut host = panel();
        let merge = stopped(RepoState::Merge, 1);
        host.update(|panel, _, cx| {
            assert!(panel.set_stopped_operation(Some(merge.clone()), cx));
            panel.set_stopped_operation(None, cx);
            panel.prefill_operation_message(&merge, "Merge".into(), cx);
            assert_eq!(panel.message(cx), "");
        });
    }

    #[test]
    fn amending_is_switched_off_while_an_operation_is_stopped() {
        let mut host = panel();
        host.update(|panel, _, cx| {
            panel.set_amend(true, cx);
            panel.prefill_amend_message("last commit".into(), cx);
        });
        let merge = Some(stopped(RepoState::Merge, 1));
        assert_eq!(report(&mut host, merge, "Merge"), "Merge");
        assert!(!host.read(|panel, _| panel.is_amending()));
    }
}

/// Drives a real `CommitPanel` in a headless window through commits and
/// checkouts.
#[cfg(test)]
mod draft_tests {
    use super::*;
    use rgitui_test_support::ViewTest;

    fn panel() -> ViewTest<CommitPanel> {
        ViewTest::open(|_, cx| {
            rgitui_settings::init_test(cx);
            CommitPanel::new(cx)
        })
    }

    fn commit(id: u8) -> Option<git2::Oid> {
        git2::Oid::from_bytes(&[id; 20]).ok()
    }

    /// Brings the checkout at `path` into view, at the commit `head`.
    fn show(host: &mut ViewTest<CommitPanel>, path: &str, head: u8) {
        host.update(|panel, _, cx| {
            panel.set_commit_target(Path::new(path), commit(head), false, cx)
        });
    }

    fn message(host: &mut ViewTest<CommitPanel>) -> String {
        host.update(|panel, _, cx| panel.message(cx))
    }

    fn amend(host: &mut ViewTest<CommitPanel>, message: &str) {
        host.update(|panel, _, cx| {
            panel.set_amend(true, cx);
            panel.prefill_amend_message(message.into(), cx);
        });
    }

    #[test]
    fn an_amend_stays_with_the_checkout_it_was_ticked_for() {
        let mut host = panel();
        show(&mut host, "/main", 1);
        amend(&mut host, "main's last commit");

        show(&mut host, "/agent", 2);
        assert!(!host.read(|panel, _| panel.is_amending()));
        assert_eq!(message(&mut host), "");

        host.update(|panel, _, cx| panel.set_message("the agent's".into(), cx));
        show(&mut host, "/main", 1);
        assert!(host.read(|panel, _| panel.is_amending()));
        assert_eq!(message(&mut host), "main's last commit");
        show(&mut host, "/agent", 2);
        assert_eq!(message(&mut host), "the agent's");
    }

    #[test]
    fn an_amend_ends_when_its_commit_is_no_longer_the_last() {
        let mut host = panel();
        show(&mut host, "/main", 1);
        amend(&mut host, "last");
        show(&mut host, "/main", 1);
        assert!(host.read(|panel, _| panel.is_amending()));

        show(&mut host, "/main", 2);
        assert!(!host.read(|panel, _| panel.is_amending()));
        assert_eq!(message(&mut host), "", "the old message goes with it");

        amend(&mut host, "newer");
        host.update(|panel, _, cx| {
            panel
                .summary_editor
                .update(cx, |e: &mut TextInput, cx| e.set_text("newer, edited", cx))
        });
        show(&mut host, "/main", 3);
        assert!(!host.read(|panel, _| panel.is_amending()));
        assert_eq!(message(&mut host), "newer, edited", "what was typed stays");
    }

    #[test]
    fn a_message_is_kept_until_its_commit_is_made() {
        let mut host = panel();
        show(&mut host, "/main", 1);
        amend(&mut host, "last");
        host.update(|panel, _, cx| {
            assert!(panel.request_commit(cx));
            assert!(!panel.request_commit(cx), "one at a time");
        });
        // HEAD moves before the outcome is reported.
        show(&mut host, "/main", 2);
        assert!(host.read(|panel, _| panel.is_amending()));
        host.update(|panel, window, cx| panel.focus(window, cx));
        host.simulate_input("x");
        assert_eq!(message(&mut host), "last", "locked");

        host.update(|panel, _, cx| panel.commit_finished(Path::new("/main"), true, cx));
        assert_eq!(message(&mut host), "");
        assert!(!host.read(|panel, _| panel.is_amending()));
        host.update(|panel, _, cx| panel.set_staged_count(1, cx));
        host.simulate_input("next");
        assert_eq!(message(&mut host), "next");
    }

    /// The panel folds itself once everything is committed, and the keys
    /// pressed next went into the field it had hidden.
    #[test]
    fn a_folded_panel_does_not_take_what_is_typed() {
        let mut host = panel();
        show(&mut host, "/main", 1);
        host.update(|panel, window, cx| {
            panel.set_staged_count(1, cx);
            panel.focus(window, cx);
        });
        host.simulate_input("fix");
        host.update(|panel, _, cx| {
            assert!(panel.request_commit(cx));
            panel.commit_finished(Path::new("/main"), true, cx);
            panel.set_staged_count(0, cx);
            panel.held_open = false;
            cx.notify();
        });
        host.draw();
        assert!(host.read(|panel, _| panel.is_collapsed()));
        host.simulate_input("z");
        assert_eq!(message(&mut host), "");

        host.update(|panel, _, cx| panel.set_staged_count(1, cx));
        host.draw();
        host.simulate_input("next");
        assert_eq!(message(&mut host), "next");
    }

    #[test]
    fn a_failed_commit_leaves_everything_as_it_was() {
        let mut host = panel();
        show(&mut host, "/main", 1);
        host.update(|panel, _, cx| {
            panel.set_staged_count(1, cx);
            panel.set_message("fix\n\nwhy".into(), cx);
            panel.co_authors.push(CoAuthor {
                name: "Ann".into(),
                email: "ann@example.com".into(),
            });
            panel.skip_hooks_override = Some(true);
        });
        let before = message(&mut host);
        host.update(|panel, _, cx| assert!(panel.request_commit(cx)));

        // The user looks at another checkout while a hook runs.
        show(&mut host, "/agent", 5);
        assert_eq!(message(&mut host), "");
        host.update(|panel, _, cx| panel.commit_finished(Path::new("/main"), false, cx));
        show(&mut host, "/main", 1);

        assert_eq!(message(&mut host), before);
        host.read(|panel, _| {
            assert!(!panel.is_committing());
            assert_eq!(panel.skip_hooks_override, Some(true));
        });
    }

    #[test]
    fn an_ai_message_for_a_checkout_left_behind_is_dropped() {
        let mut host = panel();
        show(&mut host, "/main", 1);
        host.update(|panel, _, cx| {
            panel.set_staged_count(1, cx);
            panel.set_message("old".into(), cx);
            panel.begin_ai_generation(cx);
            assert_eq!(panel.commit_blocker(cx), Some(CommitBlocker::Generating));
        });
        show(&mut host, "/agent", 2);
        host.update(|panel, _, cx| panel.apply_ai_message("new".into(), TokenUsage::default(), cx));
        assert_eq!(message(&mut host), "");
    }

    #[test]
    fn undoing_a_commit_brings_its_message_back_into_an_empty_panel() {
        let mut host = panel();
        show(&mut host, "/main", 1);
        let undone = "fix\n\nwhy\n\nCo-Authored-By: Ann <ann@example.com>\n";
        let undo = |host: &mut ViewTest<CommitPanel>, amends| {
            host.update(|panel, _, cx| {
                let undone = UndoneCommit {
                    message: undone.into(),
                    amends,
                };
                panel.restore_undone_message(Path::new("/main"), &undone, cx)
            });
        };
        undo(&mut host, None);
        assert_eq!(message(&mut host), undone.trim_end());
        host.read(|panel, cx| {
            assert_eq!(panel.co_authors.len(), 1);
            assert_eq!(panel.description_editor.read(cx).text(), "why");
            assert!(!panel.is_amending());
        });

        host.update(|panel, _, cx| panel.set_message("something new".into(), cx));
        undo(&mut host, None);
        assert_eq!(message(&mut host), "something new");

        // An undone amend is an amend waiting to be made again.
        host.update(|panel, _, cx| panel.clear_message(cx));
        undo(&mut host, commit(1));
        assert!(host.read(|panel, _| panel.is_amending()));

        // Another checkout in view gets nothing.
        host.update(|panel, _, cx| panel.clear_message(cx));
        show(&mut host, "/agent", 2);
        undo(&mut host, None);
        assert_eq!(message(&mut host), "");
        show(&mut host, "/main", 1);
        assert_eq!(message(&mut host), undone.trim_end());
    }

    #[test]
    fn clearing_unticks_amend() {
        let mut host = panel();
        show(&mut host, "/main", 1);
        amend(&mut host, "last");
        host.update(|panel, _, cx| panel.clear_message(cx));
        assert_eq!(message(&mut host), "");
        assert!(!host.read(|panel, _| panel.is_amending()));
    }

    #[test]
    fn tab_goes_through_the_co_author_form() {
        let mut host = panel();
        show(&mut host, "/main", 1);
        host.update(|panel, window, cx| {
            panel.set_staged_count(1, cx);
            panel.start_adding_co_author(window, cx);
        });
        host.simulate_input("Ann");
        host.simulate_keystroke("tab");
        host.simulate_input("ann@example.com");
        host.simulate_keystroke("shift-tab");
        host.simulate_input(" B.");
        host.simulate_keystroke("enter");
        let message = message(&mut host);
        assert_eq!(message, "\n\nCo-Authored-By: Ann B. <ann@example.com>");
        host.update(|panel, window, cx| {
            assert!(!panel.adding_co_author);
            assert!(panel.is_focused(window, cx));
        });
    }

    /// The panel with another control after it, counting the Tabs it passes on.
    struct Host {
        panel: Entity<CommitPanel>,
        passed_on: usize,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .on_action(cx.listener(|this, _: &FocusNextPanel, _, _| this.passed_on += 1))
                .on_action(cx.listener(|this, _: &FocusPrevPanel, _, _| this.passed_on += 1))
                .child(self.panel.clone())
                .child(div().id("after").tab_index(0))
        }
    }

    #[test]
    fn tab_reaches_the_toggles_and_leaves_the_panel_at_its_end() {
        let mut host = ViewTest::open(|_, cx| {
            rgitui_settings::init_test(cx);
            Host {
                panel: cx.new(CommitPanel::new),
                passed_on: 0,
            }
        });
        host.update(|host, window, cx| {
            host.panel.update(cx, |panel, cx| {
                panel.set_staged_count(1, cx);
                panel.set_message("fix".into(), cx);
                panel.focus(window, cx);
            })
        });
        // Description, Add co-author, Amend.
        for _ in 0..3 {
            host.simulate_keystroke("tab");
        }
        host.simulate_keystroke("space");
        host.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        host.update(|host, _, cx| assert!(host.panel.read(cx).is_amending()));

        // Skip hooks, the button, and out.
        for _ in 0..3 {
            assert_eq!(host.read(|host, _| host.passed_on), 0);
            host.simulate_keystroke("tab");
        }
        assert_eq!(host.read(|host, _| host.passed_on), 1);
    }
}
