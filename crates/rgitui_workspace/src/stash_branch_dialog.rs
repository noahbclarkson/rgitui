//! Dialog for creating a branch from a stash entry.
//!
//! Implements `git stash branch <branchname>` — creates a new branch at the stash's
//! commit, then applies the stash.

use gpui::prelude::*;
use gpui::{div, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Render, Window};
use rgitui_i18n::{key, t};
use rgitui_theme::Color;
use rgitui_ui::{Button, ButtonSize, ButtonStyle, IconName, TextInput, TextInputEvent};

use crate::dialog_frame::{context_line, field, field_note, Dialog};
use crate::ref_name::{self, NameProblem, RefKind};
use crate::CommandId;

/// Events emitted by the stash branch dialog.
#[derive(Debug, Clone)]
pub enum StashBranchDialogEvent {
    /// Create a branch from the stash with the given name.
    CreateBranch {
        name: String,
        stash_index: usize,
    },
    Dismissed,
}

/// A modal dialog for creating a branch from a stash entry.
pub struct StashBranchDialog {
    editor: Entity<TextInput>,
    stash_index: usize,
    error: Option<NameProblem>,
    /// Names already used by refs of this kind in the repository, so a
    /// clash is caught in the dialog rather than reported by git after it
    /// closes.
    taken: Vec<String>,
    visible: bool,
    /// Set when the dialog is shown so the next render focuses the branch-name
    /// field. Lets us focus from call sites that have no `Window` without
    /// leaving the user to click in first.
    pending_focus: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<StashBranchDialogEvent> for StashBranchDialog {}

impl StashBranchDialog {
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
            stash_index: 0,
            error: None,
            taken: Vec::new(),
            visible: false,
            pending_focus: false,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Show the dialog for creating a branch from the stash at the given
    /// index, and focus the name field on the next render.
    pub fn show_visible(&mut self, stash_index: usize, taken: Vec<String>, cx: &mut Context<Self>) {
        self.taken = taken;
        self.visible = true;
        self.pending_focus = true;
        self.stash_index = stash_index;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.set_error(None, cx);
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.set_error(None, cx);
        cx.emit(StashBranchDialogEvent::Dismissed);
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

    /// Runs a keyboard command scoped to `StashBranchDialog`.
    ///
    /// Enter is not handled here: it is propagated so the focused field's own
    /// submission fires exactly once.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            _ => cx.propagate(),
        }
    }

    fn try_create(&mut self, cx: &mut Context<Self>) {
        let branch_name = self.editor.read(cx).text().to_string();
        if let Err(error) = ref_name::check_name(&branch_name, RefKind::Branch, &self.taken) {
            self.set_error(Some(error), cx);
            cx.notify();
            return;
        }
        let idx = self.stash_index;
        self.visible = false;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.set_error(None, cx);
        cx.emit(StashBranchDialogEvent::CreateBranch {
            name: branch_name,
            stash_index: idx,
        });
        cx.notify();
    }
}

impl Render for StashBranchDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("stash-branch-dialog").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            self.editor.update(cx, |e, cx| e.focus(window, cx));
        }

        let can_create = !self.editor.read(cx).is_empty() && self.error.is_none();

        Dialog::new("stash-branch-dialog", t!("branch_dialog.from_stash.title"))
            .icon(IconName::GitBranch)
            .child(context_line(
                t!("branch_dialog.from_stash.from"),
                IconName::Stash,
                format!("stash@{{{}}}", self.stash_index),
            ))
            .child(
                field(t!("branch_dialog.name"), self.editor.clone()).child(field_note(
                    None,
                    self.error.as_ref().map(NameProblem::message),
                )),
            )
            .button(
                Button::new("cancel-stash-branch", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dismiss(cx);
                    })),
            )
            .button(
                Button::new("create-stash-branch", t!("branch_dialog.title"))
                    .icon(IconName::GitBranch)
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
                "StashBranchDialog",
                &["Menu"],
                Self::dispatch_command,
                Self::dismiss,
                cx,
            )
    }
}

#[cfg(test)]
mod tests {
    // --- StashBranchDialogEvent tests ---

    #[test]
    fn stash_branch_dialog_event_debug() {
        let event = super::StashBranchDialogEvent::Dismissed;
        assert_eq!(format!("{:?}", event), "Dismissed");
    }

    #[test]
    fn stash_branch_dialog_event_create_branch() {
        let event = super::StashBranchDialogEvent::CreateBranch {
            name: "feature-x".to_string(),
            stash_index: 2,
        };
        let debug_str = format!("{:?}", event);
        assert!(debug_str.contains("CreateBranch"));
        assert!(debug_str.contains("feature-x"));
        assert!(debug_str.contains("2"));
    }

    #[test]
    fn stash_branch_dialog_event_clone() {
        let event = super::StashBranchDialogEvent::CreateBranch {
            name: "test".to_string(),
            stash_index: 5,
        };
        let cloned = event.clone();
        if let super::StashBranchDialogEvent::CreateBranch { name, stash_index } = cloned {
            assert_eq!(name, "test");
            assert_eq!(stash_index, 5);
        } else {
            panic!("Clone should produce CreateBranch variant");
        }
    }

    #[test]
    fn stash_branch_dialog_event_create_branch_name_differs() {
        let a = super::StashBranchDialogEvent::CreateBranch {
            name: "a".to_string(),
            stash_index: 0,
        };
        let b = super::StashBranchDialogEvent::CreateBranch {
            name: "b".to_string(),
            stash_index: 0,
        };
        assert_ne!(format!("{:?}", a), format!("{:?}", b));
    }

    #[test]
    fn stash_branch_dialog_event_create_branch_stash_index_differs() {
        let a = super::StashBranchDialogEvent::CreateBranch {
            name: "feature".to_string(),
            stash_index: 0,
        };
        let b = super::StashBranchDialogEvent::CreateBranch {
            name: "feature".to_string(),
            stash_index: 1,
        };
        assert_ne!(format!("{:?}", a), format!("{:?}", b));
    }

    #[test]
    fn stash_branch_dialog_event_dismissed_vs_create_branch() {
        let dismissed = super::StashBranchDialogEvent::Dismissed;
        let create = super::StashBranchDialogEvent::CreateBranch {
            name: "feature".to_string(),
            stash_index: 0,
        };
        assert_ne!(format!("{:?}", dismissed), format!("{:?}", create));
    }
}
