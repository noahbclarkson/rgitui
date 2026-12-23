use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{
    div, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Render, SharedString,
    Window,
};
use rgitui_i18n::{key, t};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, IconName, Spinner, SpinnerSize, TextInput, TextInputEvent,
};

use crate::dialog_frame::{field, field_note, Dialog, DIALOG_WIDTH_WIDE};
use crate::folder_picker::{pick_folder, resolve_from, typed_path, FolderPick};
use crate::ref_name::{same_ref, validate_ref_name, RefNameError};
use crate::CommandId;

/// Events emitted by the worktree creation dialog.
#[derive(Debug, Clone)]
pub enum WorktreeDialogEvent {
    /// The dialog stays open until [`WorktreeDialog::finished`].
    CreateWorktree {
        name: String,
        path: PathBuf,
        /// The branch to check out; made at the checkout's HEAD when the
        /// repository has none of that name.
        branch: String,
    },
    Dismissed,
}

/// The checkout a worktree is made from.
#[derive(Debug, Clone, Default)]
pub struct WorktreeSource {
    pub repo_name: String,
    /// The checkout in view. A new branch starts at its HEAD, and a relative
    /// path is taken from it.
    pub checkout: PathBuf,
    /// What the checkout has checked out, for "from main".
    pub head: String,
    /// The local branches, each with the checkout it is checked out in.
    pub branches: Vec<(String, Option<PathBuf>)>,
}

/// What creating the worktree does about its branch.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BranchPlan {
    Create(String),
    CheckOut(String),
    /// Git lets a branch be checked out in one place only.
    InUse(String, PathBuf),
    Invalid(RefNameError),
}

impl BranchPlan {
    /// For the branch field holding `typed`, or for the worktree's own `name`
    /// when the field is empty. `None` while there is neither.
    fn of(typed: &str, name: &str, branches: &[(String, Option<PathBuf>)]) -> Option<Self> {
        let branch = if typed.is_empty() { name } else { typed };
        if branch.is_empty() {
            return None;
        }
        Some(
            match branches.iter().find(|(known, _)| same_ref(known, branch)) {
                Some((known, Some(path))) => Self::InUse(known.clone(), path.clone()),
                Some((known, None)) => Self::CheckOut(known.clone()),
                None => match validate_ref_name(branch) {
                    Ok(()) => Self::Create(branch.to_string()),
                    Err(error) => Self::Invalid(error),
                },
            },
        )
    }

    fn branch(&self) -> Option<&str> {
        match self {
            Self::Create(branch) | Self::CheckOut(branch) => Some(branch),
            Self::InUse(..) | Self::Invalid(_) => None,
        }
    }
}

/// Where a worktree called `name` goes unless the user says otherwise: beside
/// the repository, with its name in front.
fn suggested_path(repo_name: &str, name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    format!("../{repo_name}-{}", name.replace(['/', '\\'], "-"))
}

/// Why the worktree name cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorktreeNameError {
    /// Shares the branch-name wording for the rules both follow.
    Ref(RefNameError),
    /// A leading `.` or `/` would make git treat the name as a path.
    Leading,
}

impl WorktreeNameError {
    fn message(self) -> SharedString {
        match self {
            Self::Ref(error) => error.message(),
            Self::Leading => t!("worktree_dialog.error.leading"),
        }
    }
}

/// A modal dialog for creating a new Git worktree.
pub struct WorktreeDialog {
    name_editor: Entity<TextInput>,
    path_editor: Entity<TextInput>,
    branch_editor: Entity<TextInput>,
    source: WorktreeSource,
    name_error: Option<WorktreeNameError>,
    /// The path last filled in from the name. The field follows the name for
    /// as long as it still holds this.
    suggestion: String,
    /// Set when the user tried to create with no directory, so the field says
    /// what is missing; cleared as soon as they type one.
    path_missing: bool,
    /// Browse found no folder dialog to show.
    no_folder_dialog: bool,
    /// The worktree is being created: git is checking its files out.
    creating: bool,
    /// Why it could not be created, with everything typed still there.
    failure: Option<SharedString>,
    visible: bool,
    /// Set when the dialog is opened without a `Window`, so the next render can
    /// take focus. Without it the dialog never enters the focus path, and gpui
    /// dispatches actions — including `menu::Cancel` — only along that path, so
    /// Esc would not dismiss it.
    pending_focus: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<WorktreeDialogEvent> for WorktreeDialog {}

impl WorktreeDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut input = |placeholder| {
            cx.new(|cx| {
                let mut input = TextInput::new(cx);
                input.set_placeholder_message(placeholder);
                input
            })
        };
        let name_editor = input(key!("worktree_dialog.name.placeholder"));
        let path_editor = input(key!("worktree_dialog.path.placeholder"));
        let branch_editor = input(key!("worktree_dialog.branch.placeholder"));

        cx.subscribe(
            &name_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit => this.try_create(cx),
                TextInputEvent::Blurred => {}
                TextInputEvent::Changed(text) => {
                    this.name_error = if text.is_empty() {
                        None
                    } else {
                        Self::validate_name(text).err()
                    };
                    this.suggest_path(text, cx);
                    this.edited(cx);
                }
            },
        )
        .detach();

        cx.subscribe(
            &path_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit => this.try_create(cx),
                TextInputEvent::Blurred => {}
                TextInputEvent::Changed(_) => {
                    this.path_missing = false;
                    this.edited(cx);
                }
            },
        )
        .detach();

        // Enter in the optional branch field submits, as it does in the others.
        cx.subscribe(
            &branch_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit => this.try_create(cx),
                TextInputEvent::Blurred => {}
                TextInputEvent::Changed(_) => this.edited(cx),
            },
        )
        .detach();

        Self {
            name_editor,
            path_editor,
            branch_editor,
            source: WorktreeSource::default(),
            name_error: None,
            suggestion: String::new(),
            path_missing: false,
            no_folder_dialog: false,
            creating: false,
            failure: None,
            visible: false,
            pending_focus: false,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Show the dialog for a worktree of `source`, taking focus on the next
    /// render.
    pub fn show_visible(&mut self, source: WorktreeSource, cx: &mut Context<Self>) {
        self.visible = true;
        self.pending_focus = true;
        self.source = source;
        self.clear_fields(cx);
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.clear_fields(cx);
        cx.emit(WorktreeDialogEvent::Dismissed);
        cx.notify();
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// The worktree asked for was created, or could not be for the reason in
    /// `result`. Returns whether the dialog was still there to show it.
    pub fn finished(&mut self, result: Result<(), SharedString>, cx: &mut Context<Self>) -> bool {
        if !self.creating {
            return false;
        }
        self.creating = false;
        match result {
            Ok(()) => {
                self.visible = false;
                self.clear_fields(cx);
            }
            Err(reason) => self.failure = Some(reason),
        }
        cx.notify();
        true
    }

    fn clear_fields(&mut self, cx: &mut Context<Self>) {
        self.suggestion.clear();
        self.name_editor.update(cx, |e, cx| e.clear(cx));
        self.path_editor.update(cx, |e, cx| e.clear(cx));
        self.branch_editor.update(cx, |e, cx| e.clear(cx));
        self.name_error = None;
        self.path_missing = false;
        self.no_folder_dialog = false;
        self.creating = false;
        self.failure = None;
        self.sync_invalid(cx);
    }

    /// Keeps the path in step with the name until the user types their own.
    fn suggest_path(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.path_editor.read(cx).text() != self.suggestion {
            return;
        }
        self.suggestion = suggested_path(&self.source.repo_name, name);
        let suggestion = self.suggestion.clone();
        self.path_editor
            .update(cx, |e, cx| e.set_text(suggestion, cx));
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.failure = None;
        self.sync_invalid(cx);
        cx.notify();
    }

    fn branch_plan(&self, cx: &Context<Self>) -> Option<BranchPlan> {
        BranchPlan::of(
            self.branch_editor.read(cx).text().trim(),
            self.name_editor.read(cx).text(),
            &self.source.branches,
        )
    }

    /// Gives each field the error border while its note shows a problem.
    fn sync_invalid(&self, cx: &mut Context<Self>) {
        let (name, path) = (self.name_error.is_some(), self.path_missing);
        let branch = !self.branch_editor.read(cx).is_empty()
            && self
                .branch_plan(cx)
                .is_some_and(|plan| plan.branch().is_none());
        self.name_editor.update(cx, |e, cx| e.set_invalid(name, cx));
        self.path_editor.update(cx, |e, cx| e.set_invalid(path, cx));
        self.branch_editor
            .update(cx, |e, cx| e.set_invalid(branch, cx));
    }

    /// The path typed, as an absolute one; `None` while the field is empty.
    fn path(&self, cx: &Context<Self>) -> Option<PathBuf> {
        let typed = self.path_editor.read(cx).text().trim();
        (!typed.is_empty()).then(|| resolve_from(&self.source.checkout, &typed_path(typed)))
    }

    pub(crate) fn validate_name(name: &str) -> Result<(), WorktreeNameError> {
        if name.is_empty() {
            return Err(WorktreeNameError::Ref(RefNameError::Empty));
        }
        if name.chars().any(char::is_whitespace) {
            return Err(WorktreeNameError::Ref(RefNameError::Whitespace));
        }
        if name.starts_with('.') || name.starts_with('/') {
            return Err(WorktreeNameError::Leading);
        }
        if name.contains("//") {
            return Err(WorktreeNameError::Ref(RefNameError::DoubleSlash));
        }
        Ok(())
    }

    fn try_create(&mut self, cx: &mut Context<Self>) {
        if self.creating {
            return;
        }
        let name = self.name_editor.read(cx).text().to_string();
        let path = self.path(cx);
        self.name_error = Self::validate_name(&name).err();
        self.path_missing = path.is_none();
        self.sync_invalid(cx);
        cx.notify();

        let branch = self
            .branch_plan(cx)
            .and_then(|plan| plan.branch().map(str::to_string));
        if let (None, Some(path), Some(branch)) = (self.name_error, path, branch) {
            self.creating = true;
            self.failure = None;
            cx.emit(WorktreeDialogEvent::CreateWorktree { name, path, branch });
        }
    }

    /// Asks for the folder to put the worktree in; it gets one of its own
    /// there.
    fn browse(&mut self, cx: &mut Context<Self>) {
        let title = t!("worktree_dialog.browse.title");
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let pick = pick_folder(title).await;
            this.update(cx, |this, cx| {
                match pick {
                    FolderPick::Picked(folder) => {
                        let own = suggested_path(
                            &this.source.repo_name,
                            this.name_editor.read(cx).text(),
                        );
                        let path = match Path::new(&own).file_name() {
                            Some(own) => folder.join(own),
                            None => folder,
                        };
                        this.path_editor.update(cx, |e, cx| {
                            e.set_text(path.to_string_lossy().into_owned(), cx)
                        });
                    }
                    FolderPick::Unavailable => this.no_folder_dialog = true,
                    FolderPick::Cancelled => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The line under the path: what is missing, or where the worktree goes.
    fn path_note(&self, cx: &Context<Self>) -> (Option<SharedString>, Option<SharedString>) {
        if self.path_missing {
            return (None, Some(t!("worktree_dialog.error.path_missing")));
        }
        if self.no_folder_dialog {
            return (Some(t!("folder_picker.unavailable")), None);
        }
        let hint = self.path(cx).map(|path| {
            t!(
                "worktree_dialog.path.resolved",
                path = path.display().to_string()
            )
        });
        (hint, None)
    }

    /// The line under the branch: the problem with it, or what happens to it.
    fn branch_note(&self, cx: &Context<Self>) -> (Option<SharedString>, Option<SharedString>) {
        match self.branch_plan(cx) {
            None => (None, None),
            Some(BranchPlan::Create(branch)) => (
                Some(t!(
                    "worktree_dialog.branch.create",
                    branch = branch,
                    base = &self.source.head
                )),
                None,
            ),
            Some(BranchPlan::CheckOut(branch)) => (
                Some(t!("worktree_dialog.branch.check_out", branch = branch)),
                None,
            ),
            Some(BranchPlan::InUse(branch, path)) => (
                None,
                Some(t!(
                    "worktree_dialog.branch.in_use",
                    branch = branch,
                    path = path.display().to_string()
                )),
            ),
            // The name field already says what is wrong with the name.
            Some(BranchPlan::Invalid(_)) if self.branch_editor.read(cx).is_empty() => (None, None),
            Some(BranchPlan::Invalid(error)) => (None, Some(error.message())),
        }
    }

    /// Runs a keyboard command scoped to `WorktreeDialog`.
    ///
    /// Enter is not handled here: it is propagated so the focused field's own
    /// submission fires exactly once.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            _ => cx.propagate(),
        }
    }
}

impl Render for WorktreeDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("worktree-dialog").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            self.name_editor.update(cx, |e, cx| e.focus(window, cx));
        }

        let can_create = !self.creating
            && !self.name_editor.read(cx).is_empty()
            && self.name_error.is_none()
            && self.path(cx).is_some()
            && self
                .branch_plan(cx)
                .is_some_and(|plan| plan.branch().is_some());
        let tab_order = vec![
            self.name_editor.focus_handle(cx),
            self.path_editor.focus_handle(cx),
            self.branch_editor.focus_handle(cx),
        ];
        let (path_hint, path_error) = self.path_note(cx);
        let (branch_hint, branch_error) = self.branch_note(cx);

        let path_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(self.path_editor.clone()))
            .child(
                Button::new("worktree-dialog-browse", t!("common.browse"))
                    .style(ButtonStyle::Subtle)
                    .icon(IconName::Folder)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.browse(cx);
                    })),
            );

        Dialog::new("worktree-dialog", t!("common.new_worktree"))
            .icon(IconName::Folder)
            .width(DIALOG_WIDTH_WIDE)
            .tab_order(tab_order)
            .child(
                field(t!("common.name"), self.name_editor.clone()).child(field_note(
                    None,
                    self.name_error.map(WorktreeNameError::message),
                )),
            )
            .child(
                field(t!("worktree_dialog.path"), path_row)
                    .child(field_note(path_hint, path_error)),
            )
            .child(
                field(t!("worktree_dialog.branch"), self.branch_editor.clone())
                    .child(field_note(branch_hint, branch_error)),
            )
            .map(|dialog| {
                if self.creating {
                    dialog.child(
                        Spinner::new()
                            .size(SpinnerSize::Small)
                            .label(t!("worktree_dialog.creating")),
                    )
                } else if let Some(reason) = self.failure.clone() {
                    dialog.child(field_note(None, Some(reason)))
                } else {
                    dialog
                }
            })
            .button(
                Button::new("worktree-dialog-cancel", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dismiss(cx);
                    })),
            )
            .button(
                Button::new("worktree-dialog-create", t!("worktree_dialog.create"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Primary)
                    .disabled(!can_create)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.try_create(cx);
                    })),
            )
            .render(
                &self.focus_handle,
                "WorktreeDialog",
                &["Menu"],
                Self::dispatch_command,
                Self::dismiss,
                cx,
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_names_are_accepted() {
        for name in ["feature-x", "feature_x", "feature-1", "team/feature"] {
            assert_eq!(WorktreeDialog::validate_name(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn each_name_rule_reports_its_problem() {
        let cases = [
            ("", WorktreeNameError::Ref(RefNameError::Empty)),
            ("feat x", WorktreeNameError::Ref(RefNameError::Whitespace)),
            (".hidden", WorktreeNameError::Leading),
            ("/abs", WorktreeNameError::Leading),
            ("feat//x", WorktreeNameError::Ref(RefNameError::DoubleSlash)),
        ];
        for (name, expected) in cases {
            assert_eq!(WorktreeDialog::validate_name(name), Err(expected), "{name}");
        }
    }

    #[test]
    fn the_branch_note_says_what_creating_does() {
        let branches = [
            ("main".to_string(), Some(PathBuf::from("/src/app"))),
            ("free".to_string(), None),
        ];
        let plan = |typed, name| BranchPlan::of(typed, name, &branches);
        assert_eq!(plan("", ""), None);
        assert_eq!(plan("", "topic"), Some(BranchPlan::Create("topic".into())));
        assert_eq!(
            plan("fix/login", "topic"),
            Some(BranchPlan::Create("fix/login".into()))
        );
        assert_eq!(plan("free", ""), Some(BranchPlan::CheckOut("free".into())));
        assert_eq!(
            plan("main", "topic"),
            Some(BranchPlan::InUse("main".into(), "/src/app".into()))
        );
        assert_eq!(
            plan("a..b", "topic"),
            Some(BranchPlan::Invalid(RefNameError::DoubleDot))
        );
    }

    #[test]
    fn a_worktree_goes_beside_the_repository() {
        assert_eq!(suggested_path("app", "topic"), "../app-topic");
        assert_eq!(suggested_path("app", "team/topic"), "../app-team-topic");
        assert_eq!(suggested_path("app", ""), "");
    }
}
