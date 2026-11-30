use gpui::prelude::*;
use gpui::{
    div, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Render, SharedString,
    Window,
};
use rgitui_i18n::{key, t};
use rgitui_theme::Color;
use rgitui_ui::{Button, ButtonSize, ButtonStyle, IconName, TextInput, TextInputEvent};

use crate::dialog_frame::{field, field_note, Dialog, DIALOG_WIDTH_WIDE};
use crate::ref_name::RefNameError;
use crate::CommandId;

/// Events emitted by the worktree creation dialog.
#[derive(Debug, Clone)]
pub enum WorktreeDialogEvent {
    CreateWorktree {
        name: String,
        path: String,
        branch: Option<String>,
    },
    Dismissed,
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
    name_error: Option<WorktreeNameError>,
    /// Set when the user tried to create with no directory, so the field says
    /// what is missing; cleared as soon as they type one.
    path_missing: bool,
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
        let name_editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("worktree_dialog.name.placeholder"));
            ti
        });

        let path_editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("worktree_dialog.path.placeholder"));
            ti
        });

        let branch_editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("worktree_dialog.branch.placeholder"));
            ti
        });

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
                    this.sync_invalid(cx);
                    cx.notify();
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
                    this.sync_invalid(cx);
                    cx.notify();
                }
            },
        )
        .detach();

        // Enter in the optional branch field submits, as it does in the others.
        cx.subscribe(
            &branch_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| {
                if let TextInputEvent::Submit = event {
                    this.try_create(cx);
                }
            },
        )
        .detach();

        Self {
            name_editor,
            path_editor,
            branch_editor,
            name_error: None,
            path_missing: false,
            visible: false,
            pending_focus: false,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Show the dialog, optionally pre-filling the branch, taking focus on the
    /// next render.
    pub fn show_visible(&mut self, branch: Option<String>, cx: &mut Context<Self>) {
        self.visible = true;
        self.pending_focus = true;
        self.clear_fields(cx);
        if let Some(b) = branch {
            self.branch_editor.update(cx, |e, cx| e.set_text(&b, cx));
        }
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

    fn clear_fields(&mut self, cx: &mut Context<Self>) {
        self.name_editor.update(cx, |e, cx| e.clear(cx));
        self.path_editor.update(cx, |e, cx| e.clear(cx));
        self.branch_editor.update(cx, |e, cx| e.clear(cx));
        self.name_error = None;
        self.path_missing = false;
        self.sync_invalid(cx);
    }

    /// Gives each field the error border while its note shows a problem.
    fn sync_invalid(&self, cx: &mut Context<Self>) {
        let (name, path) = (self.name_error.is_some(), self.path_missing);
        self.name_editor.update(cx, |e, cx| e.set_invalid(name, cx));
        self.path_editor.update(cx, |e, cx| e.set_invalid(path, cx));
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
        let name = self.name_editor.read(cx).text().to_string();
        let path = self.path_editor.read(cx).text().trim().to_string();
        let branch_text = self.branch_editor.read(cx).text().trim().to_string();
        let branch = (!branch_text.is_empty()).then_some(branch_text);

        let name_result = Self::validate_name(&name);
        self.name_error = name_result.err();
        self.path_missing = path.is_empty();
        if name_result.is_err() || self.path_missing {
            self.sync_invalid(cx);
            cx.notify();
            return;
        }

        self.visible = false;
        self.clear_fields(cx);
        cx.emit(WorktreeDialogEvent::CreateWorktree { name, path, branch });
        cx.notify();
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

        let can_create = !self.name_editor.read(cx).is_empty()
            && !self.path_editor.read(cx).text().trim().is_empty()
            && self.name_error.is_none();
        let tab_order = vec![
            self.name_editor.focus_handle(cx),
            self.path_editor.focus_handle(cx),
            self.branch_editor.focus_handle(cx),
        ];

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
                field(t!("worktree_dialog.path"), self.path_editor.clone()).child(field_note(
                    None,
                    self.path_missing
                        .then(|| t!("worktree_dialog.error.path_missing")),
                )),
            )
            .child(field(
                t!("worktree_dialog.branch"),
                self.branch_editor.clone(),
            ))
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
                    .style(ButtonStyle::Filled)
                    .color(Color::Accent)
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
}
