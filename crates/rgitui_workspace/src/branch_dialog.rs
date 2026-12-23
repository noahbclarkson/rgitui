use gpui::prelude::*;
use gpui::{div, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Render, Window};
use rgitui_i18n::{key, t};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, CheckState, Checkbox, IconName, TextInput, TextInputEvent,
};

use crate::dialog_frame::{context_line, field, field_note, Dialog};
use crate::ref_name::{self, NameProblem, RefKind};
use crate::CommandId;

/// Events emitted by the branch creation dialog.
#[derive(Debug, Clone)]
pub enum BranchDialogEvent {
    CreateBranch {
        name: String,
        /// The revision the branch starts at.
        base_ref: String,
        /// Whether to check it out once it exists.
        switch: bool,
    },
    Dismissed,
}

/// Where a new branch starts.
#[derive(Debug, Clone, Default)]
pub struct BranchBase {
    pub revision: String,
    /// What to call it: `main (c22de99)`, or a commit's id and subject.
    pub label: String,
    /// It is the tip of a branch rather than some commit.
    pub is_branch: bool,
}

/// A modal dialog for creating a new Git branch.
pub struct BranchDialog {
    editor: Entity<TextInput>,
    base: BranchBase,
    /// Kept from one use to the next.
    switch: bool,
    error: Option<NameProblem>,
    /// Names already used by refs of this kind in the repository, so a
    /// clash is caught in the dialog rather than reported by git after it
    /// closes.
    taken: Vec<String>,
    visible: bool,
    /// Set when the dialog is shown so the next render focuses the branch-name
    /// field. Lets us focus from call sites that have no `Window` (command
    /// palette, sidebar context menu) without leaving the user to click in first.
    pending_focus: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<BranchDialogEvent> for BranchDialog {}

impl BranchDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("branch_dialog.name.placeholder"));
            ti
        });
        cx.subscribe(
            &editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit => {
                    this.try_create(cx);
                }
                TextInputEvent::Blurred => {}
                TextInputEvent::Changed(text) => {
                    let problem = ref_name::live_problem(text, RefKind::Branch, &this.taken);
                    this.set_error(problem, cx);
                    cx.notify();
                }
            },
        )
        .detach();

        Self {
            editor,
            base: BranchBase::default(),
            switch: true,
            error: None,
            taken: Vec::new(),
            visible: false,
            pending_focus: false,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Show the dialog for a branch starting at `base`, and focus the
    /// branch-name field on the next render.
    pub fn show_visible(&mut self, base: BranchBase, taken: Vec<String>, cx: &mut Context<Self>) {
        self.taken = taken;
        self.visible = true;
        self.pending_focus = true;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.set_error(None, cx);
        self.base = base;
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.set_error(None, cx);
        cx.emit(BranchDialogEvent::Dismissed);
        cx.notify();
    }

    /// Shows `error` under the field (or clears it) and gives the field the
    /// matching error border.
    fn set_error(&mut self, error: Option<NameProblem>, cx: &mut Context<Self>) {
        let invalid = error.is_some();
        self.error = error;
        self.editor.update(cx, |e, cx| e.set_invalid(invalid, cx));
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    fn try_create(&mut self, cx: &mut Context<Self>) {
        let branch_name = self.editor.read(cx).text().to_string();
        if let Err(error) = ref_name::check_name(&branch_name, RefKind::Branch, &self.taken) {
            self.set_error(Some(error), cx);
            cx.notify();
            return;
        }

        let base_ref = self.base.revision.clone();
        self.visible = false;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.set_error(None, cx);
        cx.emit(BranchDialogEvent::CreateBranch {
            name: branch_name,
            base_ref,
            switch: self.switch,
        });
        cx.notify();
    }

    /// Runs a keyboard command scoped to `BranchDialog`.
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

impl Render for BranchDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("branch-dialog").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            self.editor.update(cx, |e, cx| e.focus(window, cx));
        }

        let can_create = !self.editor.read(cx).is_empty() && self.error.is_none();

        Dialog::new("branch-dialog", t!("branch_dialog.title"))
            .icon(IconName::GitBranch)
            .child(context_line(
                t!("branch_dialog.from"),
                if self.base.is_branch {
                    IconName::GitBranch
                } else {
                    IconName::GitCommit
                },
                self.base.label.clone(),
            ))
            .child(
                field(t!("branch_dialog.name"), self.editor.clone()).child(field_note(
                    None,
                    self.error.as_ref().map(NameProblem::message),
                )),
            )
            .child(
                Checkbox::new(
                    "branch-dialog-switch",
                    if self.switch {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    },
                )
                .label(t!("branch_dialog.switch"))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.switch = !this.switch;
                    cx.notify();
                })),
            )
            .button(
                Button::new("cancel-branch", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dismiss(cx);
                    })),
            )
            .button(
                Button::new("create-branch", t!("common.create"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Primary)
                    .disabled(!can_create)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.try_create(cx);
                    })),
            )
            .render(
                &self.focus_handle,
                "BranchDialog",
                &["Menu"],
                Self::dispatch_command,
                Self::dismiss,
                cx,
            )
    }
}

#[cfg(test)]
mod branch_dialog_event_tests {
    use super::*;

    #[test]
    fn test_branch_dialog_event_debug() {
        let event = BranchDialogEvent::Dismissed;
        assert_eq!(format!("{:?}", event), "Dismissed");

        let event = BranchDialogEvent::CreateBranch {
            name: "feat/test".to_string(),
            base_ref: "HEAD".to_string(),
            switch: true,
        };
        assert_eq!(
            format!("{:?}", event),
            "CreateBranch { name: \"feat/test\", base_ref: \"HEAD\", switch: true }"
        );
    }

    #[test]
    fn test_branch_dialog_event_match() {
        let event = BranchDialogEvent::CreateBranch {
            name: "feature".to_string(),
            base_ref: "main".to_string(),
            switch: false,
        };
        if let BranchDialogEvent::CreateBranch { name, base_ref, .. } = event {
            assert_eq!(name, "feature");
            assert_eq!(base_ref, "main");
        } else {
            panic!("Expected CreateBranch");
        }

        let event = BranchDialogEvent::Dismissed;
        if let BranchDialogEvent::Dismissed = event {
            // expected
        } else {
            panic!("Expected Dismissed");
        }
    }
}
