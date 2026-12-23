use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{div, ClickEvent, Context, EventEmitter, FocusHandle, Render, SharedString, Window};
use rgitui_diff::DiffOperation;
use rgitui_git::{PartialChange, RepoState, ResetMode, StashEntry};
use rgitui_i18n::{t, tp, Message};
use rgitui_theme::Color;
use rgitui_ui::{Button, ButtonSize, ButtonStyle, IconName, Label, LabelSize, TintColor};

use crate::dialog_frame::{context_line, Dialog, DIALOG_WIDTH_WIDE};
use crate::CommandId;

/// The action that was confirmed (so the workspace knows what to do).
#[derive(Debug, Clone, PartialEq)]
pub enum ConfirmAction {
    DiscardFile(String),
    /// Discard an untracked file, which deletes it.
    DeleteUntrackedFile(String),
    /// Discard the unstaged changes to `paths`, all inside `folder`. The
    /// `untracked` ones among them are deleted.
    DiscardFiles {
        folder: String,
        paths: Vec<PathBuf>,
        untracked: usize,
    },
    /// Discard the changes to `files` tracked files.
    DiscardAll {
        files: usize,
    },
    /// Delete `files` untracked files.
    CleanUntracked {
        files: usize,
    },
    /// Force push to `branch` on `remote`, when they are known.
    ForcePush {
        branch: Option<String>,
        remote: Option<String>,
    },
    StashDrop {
        oid: git2::Oid,
        message: String,
    },
    BranchDelete {
        name: String,
        /// A branch that holds all of its commits.
        merged_into: Option<String>,
    },
    /// Discard some hunks or lines of a file's unstaged diff, in `worktree`.
    DiscardPart {
        change: PartialChange,
        worktree: PathBuf,
    },
    /// Push the branch of every open repository, given by name.
    PushAll(Vec<String>),
    /// Pull the branch of every open repository, given by name.
    PullAll(Vec<String>),
    TagDelete(String),
    RemoveRemote(String),
    /// Reset the checkout at `worktree`.
    Reset {
        mode: ResetMode,
        /// `None` keeps the checkout on its commit and only drops changes.
        commit: Option<git2::Oid>,
        /// The branch that moves; none while HEAD is detached.
        branch: Option<String>,
        worktree: PathBuf,
        /// The checkout's name, when the repository has more than one.
        worktree_name: Option<String>,
    },
    /// Abort the merge, rebase or other operation the repository is in.
    AbortOperation(RepoState),
    WorktreeRemove(String),
    /// Remove the worktree at `path` and delete `branch`, the branch it has
    /// checked out.
    WorktreeRemoveWithBranch {
        path: String,
        branch: String,
    },
}

impl ConfirmAction {
    pub fn drop_stash(stash: &StashEntry) -> Self {
        Self::StashDrop {
            oid: stash.oid,
            message: stash.message.clone(),
        }
    }
}

/// Events emitted by the confirmation dialog.
#[derive(Debug, Clone)]
pub enum ConfirmDialogEvent {
    Confirmed(ConfirmAction),
    Cancelled,
}

/// A modal confirmation dialog for destructive operations. Its title and
/// warning come from the action and are translated when drawn.
pub struct ConfirmDialog {
    visible: bool,
    action: Option<ConfirmAction>,
    /// Something about this particular case the general warning does not
    /// say, such as a branch holding commits nothing else has.
    warning: Option<Message>,
    focus_handle: FocusHandle,
    pending_focus: bool,
}

impl EventEmitter<ConfirmDialogEvent> for ConfirmDialog {}

impl ConfirmDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            visible: false,
            action: None,
            warning: None,
            focus_handle: cx.focus_handle(),
            pending_focus: false,
        }
    }

    /// Ask to confirm `action`. Focus moves to the dialog on its next draw.
    pub fn show_visible(&mut self, action: ConfirmAction, cx: &mut Context<Self>) {
        self.show_with_warning(action, None, cx);
    }

    /// Ask to confirm `action`, with `warning` under the usual text.
    pub fn show_with_warning(
        &mut self,
        action: ConfirmAction,
        warning: Option<Message>,
        cx: &mut Context<Self>,
    ) {
        self.action = Some(action);
        self.warning = warning;
        self.visible = true;
        self.pending_focus = true;
        cx.notify();
    }

    /// Carry out `action` without asking, as if it had been confirmed: for
    /// when the user turned confirmations of destructive operations off.
    pub fn confirm_without_asking(&mut self, action: ConfirmAction, cx: &mut Context<Self>) {
        cx.emit(ConfirmDialogEvent::Confirmed(action));
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(action) = self.action.take() {
            self.visible = false;
            cx.emit(ConfirmDialogEvent::Confirmed(action));
            cx.notify();
        }
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.action = None;
        cx.emit(ConfirmDialogEvent::Cancelled);
        cx.notify();
    }

    /// Runs a keyboard command scoped to `ConfirmDialog`.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.cancel(cx),
            CommandId::Confirm => self.confirm(cx),
            _ => cx.propagate(),
        }
    }

    /// Whether `action` loses something: every one but the resets that keep
    /// the changes, and an ordinary push or pull.
    fn is_destructive(action: &ConfirmAction) -> bool {
        !matches!(
            action,
            ConfirmAction::Reset {
                mode: ResetMode::Soft | ResetMode::Mixed,
                ..
            } | ConfirmAction::PushAll(_)
                | ConfirmAction::PullAll(_)
        )
    }

    fn severity_icon(action: &ConfirmAction) -> IconName {
        match action {
            ConfirmAction::ForcePush { .. }
            | ConfirmAction::AbortOperation(_)
            | ConfirmAction::Reset {
                mode: ResetMode::Hard,
                ..
            } => IconName::AlertTriangle,
            ConfirmAction::Reset { .. } => IconName::Undo,
            ConfirmAction::PushAll(_) => IconName::ArrowUp,
            ConfirmAction::PullAll(_) => IconName::ArrowDown,
            _ => IconName::Trash,
        }
    }

    /// The confirm button's label for `action`, in the active language.
    fn confirm_label(action: &Option<ConfirmAction>) -> SharedString {
        match action {
            Some(
                ConfirmAction::DiscardFile(_)
                | ConfirmAction::DiscardFiles { .. }
                | ConfirmAction::DiscardPart { .. }
                | ConfirmAction::DiscardAll { .. },
            ) => {
                t!("confirm.discard")
            }
            Some(ConfirmAction::DeleteUntrackedFile(_)) => t!("confirm.delete_file"),
            Some(ConfirmAction::CleanUntracked { .. }) => t!("confirm.clean"),
            Some(ConfirmAction::BranchDelete { .. }) => t!("confirm.delete_branch"),
            Some(ConfirmAction::TagDelete(_)) => t!("confirm.delete_tag"),
            Some(ConfirmAction::RemoveRemote(_)) => t!("confirm.remove"),
            Some(ConfirmAction::StashDrop { .. }) => t!("confirm.drop_stash"),
            Some(ConfirmAction::Reset { commit: None, .. }) => t!("confirm.discard"),
            Some(ConfirmAction::Reset { mode, .. }) => match mode {
                ResetMode::Hard => t!("confirm.reset_hard"),
                ResetMode::Mixed => t!("confirm.reset_mixed"),
                ResetMode::Soft => t!("confirm.reset_soft"),
            },
            Some(ConfirmAction::AbortOperation(_)) => t!("common.abort"),
            Some(ConfirmAction::ForcePush { .. }) => t!("confirm.force_push"),
            Some(ConfirmAction::PushAll(_)) => t!("confirm.push_all"),
            Some(ConfirmAction::PullAll(_)) => t!("confirm.pull_all"),
            Some(ConfirmAction::WorktreeRemove(_)) => t!("confirm.remove_worktree"),
            Some(ConfirmAction::WorktreeRemoveWithBranch { .. }) => {
                t!("confirm.remove_worktree_branch")
            }
            None => t!("confirm.confirm"),
        }
    }

    /// The title and warning for `action`, in the active language.
    fn text(action: &ConfirmAction) -> (SharedString, SharedString) {
        match action {
            ConfirmAction::DiscardFile(path) => (
                t!("confirm.title.discard_file"),
                t!("confirm.body.discard_file", path = path),
            ),
            ConfirmAction::DeleteUntrackedFile(path) => (
                t!("confirm.title.delete_untracked_file"),
                t!("confirm.body.delete_untracked_file", path = path),
            ),
            ConfirmAction::DiscardFiles {
                folder,
                paths,
                untracked,
            } => (
                t!("confirm.title.discard_file"),
                if *untracked == paths.len() {
                    tp!(
                        "confirm.body.delete_untracked_files",
                        *untracked,
                        folder = folder
                    )
                } else if *untracked > 0 {
                    tp!(
                        "confirm.body.discard_files_untracked",
                        *untracked,
                        folder = folder
                    )
                } else {
                    tp!("confirm.body.discard_files", paths.len(), folder = folder)
                },
            ),
            ConfirmAction::PushAll(repositories) => (
                t!("confirm.push_all"),
                tp!(
                    "confirm.body.push_all",
                    repositories.len(),
                    repositories = repositories.join(", ")
                ),
            ),
            ConfirmAction::PullAll(repositories) => (
                t!("confirm.pull_all"),
                tp!(
                    "confirm.body.pull_all",
                    repositories.len(),
                    repositories = repositories.join(", ")
                ),
            ),
            ConfirmAction::DiscardPart { change, .. } => (
                DiffOperation::Discard.selection_label(&change.selection),
                t!(
                    "confirm.body.discard_part",
                    path = change.displayed.path.display()
                ),
            ),
            ConfirmAction::DiscardAll { files } => (
                t!("confirm.title.discard_all"),
                tp!("confirm.body.discard_all", *files),
            ),
            ConfirmAction::CleanUntracked { files } => (
                t!("confirm.title.clean_untracked"),
                tp!("confirm.body.clean_untracked", *files),
            ),
            ConfirmAction::ForcePush { branch, remote } => (
                t!("confirm.title.force_push"),
                match branch.as_ref().zip(remote.as_ref()) {
                    Some((branch, remote)) => {
                        t!(
                            "confirm.body.force_push_to",
                            branch = branch,
                            remote = remote
                        )
                    }
                    None => t!("confirm.body.force_push"),
                },
            ),
            ConfirmAction::StashDrop { message, .. } => (
                t!("confirm.title.drop_stash"),
                t!("confirm.body.drop_stash", message = message),
            ),
            ConfirmAction::BranchDelete { name, merged_into } => (
                t!("confirm.title.delete_branch", branch = name),
                match merged_into {
                    Some(into) => t!("confirm.body.delete_branch_merged", into = into),
                    None => t!("confirm.body.delete_branch"),
                },
            ),
            ConfirmAction::TagDelete(name) => (
                t!("confirm.title.delete_tag", tag = name),
                t!("confirm.body.delete_tag"),
            ),
            ConfirmAction::RemoveRemote(name) => (
                t!("confirm.title.remove_remote"),
                t!("confirm.body.remove_remote", remote = name),
            ),
            ConfirmAction::Reset {
                mode,
                commit,
                branch,
                ..
            } => (
                match (mode, commit, branch) {
                    (_, None, _) => t!("confirm.title.discard_all"),
                    (_, Some(commit), Some(branch)) => t!(
                        "confirm.title.reset_branch",
                        branch = branch,
                        commit = short_id(commit)
                    ),
                    (_, Some(commit), None) => {
                        t!("confirm.title.reset", commit = short_id(commit))
                    }
                },
                match (mode, commit) {
                    (_, None) => t!("confirm.body.reset_hard_head"),
                    (ResetMode::Hard, _) => t!("confirm.body.reset_hard"),
                    (ResetMode::Mixed, _) => t!("confirm.body.reset_mixed"),
                    (ResetMode::Soft, _) => t!("confirm.body.reset_soft"),
                },
            ),
            ConfirmAction::AbortOperation(state) => (abort_title(*state), t!("confirm.body.abort")),
            ConfirmAction::WorktreeRemove(path) => (
                t!("confirm.title.remove_worktree"),
                t!("confirm.body.remove_worktree", path = path),
            ),
            ConfirmAction::WorktreeRemoveWithBranch { path, branch } => (
                t!("confirm.title.remove_worktree_branch"),
                t!(
                    "confirm.body.remove_worktree_branch",
                    path = path,
                    branch = branch
                ),
            ),
        }
    }
}

/// A commit id cut to the seven characters the graph shows.
fn short_id(commit: &git2::Oid) -> String {
    format!("{commit:.7}")
}

fn abort_title(state: RepoState) -> SharedString {
    match state {
        RepoState::Merge => t!("confirm.title.abort_merge"),
        RepoState::Rebase | RepoState::RebaseInteractive | RepoState::RebaseMerge => {
            t!("confirm.title.abort_rebase")
        }
        RepoState::CherryPick | RepoState::CherryPickSequence => {
            t!("confirm.title.abort_cherry_pick")
        }
        RepoState::Revert | RepoState::RevertSequence => t!("confirm.title.abort_revert"),
        RepoState::Bisect => t!("confirm.title.abort_bisect"),
        RepoState::ApplyMailbox | RepoState::ApplyMailboxOrRebase => {
            t!("confirm.title.abort_apply")
        }
        RepoState::Clean => t!("confirm.title.abort"),
    }
}

impl Render for ConfirmDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("confirm-dialog").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            self.focus_handle.focus(window, cx);
        }

        let (title, message) = self.action.as_ref().map(Self::text).unwrap_or_default();
        let icon = self
            .action
            .as_ref()
            .map_or(IconName::Check, Self::severity_icon);
        let confirm_label = Self::confirm_label(&self.action);
        let is_destructive = self.action.as_ref().is_some_and(Self::is_destructive);

        let worktree = match &self.action {
            Some(ConfirmAction::Reset { worktree_name, .. }) => worktree_name.clone(),
            _ => None,
        };

        // Wide enough that the Enter/Esc hint is never cut short beside a
        // long verb such as "Force Push": here Enter runs the destructive
        // action, so the hint has to stay readable.
        Dialog::new("confirm-dialog", title)
            .icon(icon)
            .width(DIALOG_WIDTH_WIDE)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when_some(worktree, |body, worktree| {
                        body.child(context_line(
                            t!("confirm.worktree"),
                            IconName::Folder,
                            worktree,
                        ))
                    })
                    .child(Label::new(message).size(LabelSize::Small))
                    .when_some(self.warning.as_ref(), |body, warning| {
                        body.child(
                            Label::new(warning.translated())
                                .size(LabelSize::Small)
                                .color(Color::Warning),
                        )
                    }),
            )
            .hint(t!("common.confirm_hint"))
            .button(
                Button::new("confirm-cancel", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.cancel(cx);
                    })),
            )
            .button(
                Button::new("confirm-ok", confirm_label)
                    .size(ButtonSize::Default)
                    .map(|button| {
                        // A destructive action is tinted with its severity
                        // rather than given the accent, which says "go".
                        if is_destructive {
                            button
                                .style(ButtonStyle::Tinted(TintColor::Error))
                                .color(Color::Error)
                        } else {
                            button.style(ButtonStyle::Primary)
                        }
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.confirm(cx);
                    })),
            )
            .render(
                &self.focus_handle,
                "ConfirmDialog",
                &["Menu"],
                Self::dispatch_command,
                Self::cancel,
                cx,
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stash_drop(id: u8) -> ConfirmAction {
        ConfirmAction::drop_stash(&StashEntry {
            index: 0,
            message: "On main: parser".into(),
            oid: git2::Oid::from_bytes(&[id; 20]).unwrap(),
            time: None,
        })
    }

    fn branch_delete(merged_into: Option<&str>) -> ConfirmAction {
        ConfirmAction::BranchDelete {
            name: "feature".into(),
            merged_into: merged_into.map(String::from),
        }
    }

    fn force_push() -> ConfirmAction {
        ConfirmAction::ForcePush {
            branch: Some("main".into()),
            remote: Some("origin".into()),
        }
    }

    fn reset(mode: ResetMode, commit: Option<&str>, branch: Option<&str>) -> ConfirmAction {
        ConfirmAction::Reset {
            mode,
            commit: commit.map(|id| git2::Oid::from_str(id).unwrap()),
            branch: branch.map(String::from),
            worktree: PathBuf::from("/src/app"),
            worktree_name: None,
        }
    }

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    // ConfirmAction

    #[test]
    fn confirm_action_all_variants_clone() {
        let actions = vec![
            ConfirmAction::DiscardFile("foo.txt".into()),
            ConfirmAction::DiscardAll { files: 2 },
            ConfirmAction::CleanUntracked { files: 1 },
            force_push(),
            stash_drop(1),
            branch_delete(None),
            ConfirmAction::TagDelete("v1.0".into()),
            ConfirmAction::RemoveRemote("origin".into()),
            reset(ResetMode::Hard, Some(COMMIT), Some("main")),
            ConfirmAction::AbortOperation(RepoState::Merge),
            ConfirmAction::WorktreeRemove("/path/to/worktree".into()),
        ];
        for a in actions {
            let c = a.clone();
            assert_eq!(format!("{:?}", a), format!("{:?}", c));
        }
    }

    #[test]
    fn confirm_action_eq_different_variants() {
        assert!(stash_drop(1) != stash_drop(2));
        assert!(branch_delete(None) != branch_delete(Some("main")));
    }

    // ConfirmDialogEvent

    #[test]
    fn confirm_dialog_event_variants() {
        let confirmed = ConfirmDialogEvent::Confirmed(ConfirmAction::DiscardAll { files: 2 });
        let cancelled = ConfirmDialogEvent::Cancelled;
        assert_eq!(
            format!("{:?}", confirmed),
            "Confirmed(DiscardAll { files: 2 })"
        );
        assert_eq!(format!("{:?}", cancelled), "Cancelled");
    }

    #[test]
    fn confirm_dialog_event_clone() {
        let evt = ConfirmDialogEvent::Confirmed(force_push());
        let clone = evt.clone();
        assert_eq!(format!("{:?}", evt), format!("{:?}", clone));
    }

    // is_destructive

    #[test]
    fn everything_but_a_reset_that_keeps_changes_is_destructive() {
        for action in [
            force_push(),
            stash_drop(1),
            branch_delete(None),
            reset(ResetMode::Hard, None, None),
            ConfirmAction::WorktreeRemove("/tmp/wt".into()),
        ] {
            assert!(ConfirmDialog::is_destructive(&action), "{action:?}");
        }
        for action in [
            reset(ResetMode::Soft, Some(COMMIT), None),
            reset(ResetMode::Mixed, Some(COMMIT), None),
            ConfirmAction::PushAll(vec!["app".into()]),
            ConfirmAction::PullAll(vec!["app".into()]),
        ] {
            assert!(!ConfirmDialog::is_destructive(&action), "{action:?}");
        }
    }

    // confirm_label

    #[test]
    fn confirm_label_matches_action() {
        let cases: Vec<(Option<ConfirmAction>, &'static str)> = vec![
            (Some(ConfirmAction::DiscardFile("a".into())), "Discard"),
            (
                Some(ConfirmAction::DeleteUntrackedFile("a".into())),
                "Delete File",
            ),
            (Some(ConfirmAction::DiscardAll { files: 1 }), "Discard"),
            (Some(ConfirmAction::CleanUntracked { files: 1 }), "Clean"),
            (Some(branch_delete(None)), "Delete Branch"),
            (Some(ConfirmAction::TagDelete("v".into())), "Delete Tag"),
            (Some(ConfirmAction::RemoveRemote("o".into())), "Remove"),
            (Some(stash_drop(1)), "Drop Stash"),
            (Some(reset(ResetMode::Hard, None, None)), "Discard"),
            (
                Some(reset(ResetMode::Soft, Some(COMMIT), None)),
                "Soft Reset",
            ),
            (
                Some(reset(ResetMode::Mixed, Some(COMMIT), None)),
                "Mixed Reset",
            ),
            (
                Some(ConfirmAction::AbortOperation(RepoState::Rebase)),
                "Abort",
            ),
            (Some(force_push()), "Force Push"),
            (
                Some(ConfirmAction::WorktreeRemove("/tmp/wt".into())),
                "Remove Worktree",
            ),
            (None, "Confirm"),
        ];
        for (action, expected) in cases {
            assert_eq!(ConfirmDialog::confirm_label(&action).as_ref(), expected);
        }
    }

    #[test]
    fn push_all_names_every_repository() {
        let action = ConfirmAction::PushAll(vec!["app (main)".into(), "docs (draft)".into()]);
        let (_, body) = ConfirmDialog::text(&action);
        assert!(body.contains("app (main), docs (draft)"), "got {body}");
        assert_eq!(
            ConfirmDialog::confirm_label(&Some(action)).as_ref(),
            "Push All"
        );
    }

    // severity_icon

    #[test]
    fn a_trash_icon_is_only_for_what_is_deleted() {
        let icon = |action| ConfirmDialog::severity_icon(&action);
        assert_eq!(icon(force_push()), IconName::AlertTriangle);
        assert_eq!(
            icon(ConfirmAction::AbortOperation(RepoState::Merge)),
            IconName::AlertTriangle
        );
        assert_eq!(icon(stash_drop(1)), IconName::Trash);
        assert_eq!(icon(branch_delete(None)), IconName::Trash);
    }

    // text

    #[test]
    fn text_names_what_the_action_touches() {
        let text = |action| ConfirmDialog::text(&action);
        assert_eq!(
            text(stash_drop(1)).1.as_ref(),
            "This deletes 'On main: parser' and the changes saved in it. Undo can bring it back."
        );
        assert_eq!(
            text(reset(ResetMode::Hard, Some(COMMIT), Some("main")))
                .0
                .as_ref(),
            "Reset main to 0123456?"
        );
        assert_eq!(
            text(ConfirmAction::AbortOperation(RepoState::RebaseInteractive))
                .0
                .as_ref(),
            "Abort Rebase"
        );
        assert_eq!(text(branch_delete(None)).0.as_ref(), "Delete feature?");
        assert_eq!(
            text(branch_delete(Some("main"))).1.as_ref(),
            "It is merged into main, so no commits are lost."
        );
        assert!(text(force_push())
            .1
            .starts_with("This replaces main on origin with yours."));
        assert!(text(ConfirmAction::CleanUntracked { files: 1 })
            .1
            .starts_with("This deletes 1 untracked file from disk."));
        assert!(text(ConfirmAction::DiscardAll { files: 3 })
            .1
            .contains("to 3 tracked files."));
    }
}
