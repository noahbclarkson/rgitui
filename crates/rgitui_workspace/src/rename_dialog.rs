use gpui::prelude::*;
use gpui::{div, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Render, Window};
use rgitui_i18n::t;
use rgitui_theme::Color;
use rgitui_ui::{Button, ButtonSize, ButtonStyle, IconName, TextInput, TextInputEvent};

use crate::dialog_frame::{context_line, field, field_note, Dialog};
use crate::ref_name::{self, NameProblem, RefKind};
use crate::CommandId;

/// Events emitted by the rename dialog.
#[derive(Debug, Clone)]
pub enum RenameDialogEvent {
    Rename { old_name: String, new_name: String },
    Dismissed,
}

/// A modal dialog for renaming a Git branch.
pub struct RenameDialog {
    old_name: String,
    editor: Entity<TextInput>,
    error: Option<NameProblem>,
    /// Names already used by refs of this kind in the repository, so a
    /// clash is caught in the dialog rather than reported by git after it
    /// closes.
    taken: Vec<String>,
    visible: bool,
    /// Set when the dialog is shown so the next render focuses the name field.
    /// Lets us focus from call sites that have no `Window` without leaving the
    /// user to click in first.
    pending_focus: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<RenameDialogEvent> for RenameDialog {}

impl RenameDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            // An example of the expected shape, not prose: the same in every
            // language.
            ti.set_placeholder("new-branch-name");
            ti
        });
        cx.subscribe(
            &editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit => {
                    this.try_rename(cx);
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
            old_name: String::new(),
            editor,
            error: None,
            taken: Vec::new(),
            visible: false,
            pending_focus: false,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Show the dialog for renaming the given branch.
    pub fn show_visible(&mut self, old_name: String, taken: Vec<String>, cx: &mut Context<Self>) {
        // The branch being renamed may keep its own name (or change only its
        // case), so it is not a clash.
        self.taken = taken.into_iter().filter(|name| *name != old_name).collect();
        self.old_name = old_name.clone();
        self.editor.update(cx, |e, cx| e.set_text(old_name, cx));
        self.set_error(None, cx);
        self.visible = true;
        self.pending_focus = true;
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.old_name.clear();
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.set_error(None, cx);
        cx.emit(RenameDialogEvent::Dismissed);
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

    fn try_rename(&mut self, cx: &mut Context<Self>) {
        let new_name = self.editor.read(cx).text().to_string();
        if new_name == self.old_name {
            self.dismiss(cx);
            return;
        }
        if let Err(error) = ref_name::check_name(&new_name, RefKind::Branch, &self.taken) {
            self.set_error(Some(error), cx);
            cx.notify();
            return;
        }

        let old = self.old_name.clone();
        self.visible = false;
        self.old_name.clear();
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.set_error(None, cx);
        cx.emit(RenameDialogEvent::Rename {
            old_name: old,
            new_name,
        });
        cx.notify();
    }

    /// Runs a keyboard command scoped to `RenameDialog`.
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

impl Render for RenameDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("rename-dialog").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            // Open with the old name selected, so typing replaces it.
            self.editor.update(cx, |e, cx| {
                e.focus(window, cx);
                e.select_all(cx);
            });
        }

        let new_name = self.editor.read(cx).text();
        let can_rename = !new_name.is_empty() && self.error.is_none() && new_name != self.old_name;

        Dialog::new("rename-dialog", t!("rename_dialog.title"))
            .icon(IconName::Edit)
            .child(context_line(
                t!("rename_dialog.current"),
                IconName::GitBranch,
                self.old_name.clone(),
            ))
            .child(
                field(t!("rename_dialog.new"), self.editor.clone()).child(field_note(
                    None,
                    self.error.as_ref().map(NameProblem::message),
                )),
            )
            .button(
                Button::new("cancel-rename", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dismiss(cx);
                    })),
            )
            .button(
                Button::new("do-rename", t!("rename_dialog.rename"))
                    .icon(IconName::Edit)
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Filled)
                    .color(Color::Accent)
                    .disabled(!can_rename)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.try_rename(cx);
                    })),
            )
            .render(
                &self.focus_handle,
                "RenameDialog",
                &["Menu"],
                Self::dispatch_command,
                Self::dismiss,
                cx,
            )
    }
}
