//! Naming and deleting workspaces: the dialog behind New, Rename and Delete
//! Workspace.

use gpui::prelude::*;
use gpui::{div, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Render, Window};
use rgitui_i18n::t;
use rgitui_theme::Color;
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, IconName, Label, LabelSize, TextInput, TextInputEvent,
    TintColor,
};

use crate::dialog_frame::{field, Dialog};
use crate::CommandId;

/// What the dialog is asking.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    /// A name for a new, empty workspace.
    Create,
    Rename {
        id: String,
        current: String,
    },
    /// Confirmation before forgetting a workspace.
    Delete {
        id: String,
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceDialogEvent {
    Create(String),
    Rename { id: String, name: String },
    Delete(String),
}

/// The name a field holds, trimmed, or `None` when it is blank.
pub(crate) fn entered_name(text: &str) -> Option<String> {
    let name = text.trim();
    (!name.is_empty()).then(|| name.to_string())
}

pub struct WorkspaceDialog {
    mode: Option<Mode>,
    editor: Entity<TextInput>,
    pending_focus: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<WorkspaceDialogEvent> for WorkspaceDialog {}

impl WorkspaceDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let editor = cx.new(TextInput::new);
        cx.subscribe(
            &editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit => this.confirm(cx),
                TextInputEvent::Changed(_) => cx.notify(),
                TextInputEvent::Blurred => {}
            },
        )
        .detach();
        Self {
            mode: None,
            editor,
            pending_focus: false,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.mode.is_some()
    }

    /// Asks for the name of a new workspace, offering `suggested`.
    pub fn show_create(&mut self, suggested: String, cx: &mut Context<Self>) {
        self.open(Mode::Create, suggested, cx);
    }

    pub fn show_rename(&mut self, id: String, current: String, cx: &mut Context<Self>) {
        self.open(
            Mode::Rename {
                id,
                current: current.clone(),
            },
            current,
            cx,
        );
    }

    pub fn show_delete(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        self.open(Mode::Delete { id, name }, String::new(), cx);
    }

    fn open(&mut self, mode: Mode, text: String, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.set_text(text, cx));
        self.mode = Some(mode);
        self.pending_focus = true;
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.mode.take().is_some() {
            self.editor.update(cx, |editor, cx| editor.clear(cx));
            cx.notify();
        }
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let name = entered_name(self.editor.read(cx).text());
        let event = match (&self.mode, name) {
            (Some(Mode::Create), Some(name)) => WorkspaceDialogEvent::Create(name),
            (Some(Mode::Rename { id, .. }), Some(name)) => WorkspaceDialogEvent::Rename {
                id: id.clone(),
                name,
            },
            (Some(Mode::Delete { id, .. }), _) => WorkspaceDialogEvent::Delete(id.clone()),
            _ => return,
        };
        self.dismiss(cx);
        cx.emit(event);
    }

    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            CommandId::Confirm if matches!(self.mode, Some(Mode::Delete { .. })) => {
                self.confirm(cx)
            }
            _ => cx.propagate(),
        }
    }
}

impl Render for WorkspaceDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(mode) = self.mode.clone() else {
            return div().id("workspace-dialog").into_any_element();
        };
        let deleting = matches!(mode, Mode::Delete { .. });
        if std::mem::take(&mut self.pending_focus) {
            if deleting {
                self.focus_handle.focus(window, cx);
            } else {
                self.editor.update(cx, |editor, cx| {
                    editor.focus(window, cx);
                    editor.select_all(cx);
                });
            }
        }
        let can_confirm = deleting || entered_name(self.editor.read(cx).text()).is_some();

        let (title, icon, confirm_label) = match &mode {
            Mode::Create => (
                t!("workspace_dialog.create.title"),
                IconName::Workspace,
                t!("workspace_dialog.create.confirm"),
            ),
            Mode::Rename { .. } => (
                t!("workspace_dialog.rename.title"),
                IconName::Edit,
                t!("workspace_dialog.rename.confirm"),
            ),
            Mode::Delete { .. } => (
                t!("workspace_dialog.delete.title"),
                IconName::Trash,
                t!("workspace_dialog.delete.confirm"),
            ),
        };

        let dialog = Dialog::new("workspace-dialog", title).icon(icon);
        let dialog = match &mode {
            Mode::Delete { name, .. } => dialog.child(
                Label::new(t!("workspace_dialog.delete.body", name = name))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            ),
            Mode::Rename { current, .. } => dialog.child(field(
                t!("workspace_dialog.rename.field", current = current),
                self.editor.clone(),
            )),
            Mode::Create => dialog.child(field(
                t!("workspace_dialog.create.field"),
                self.editor.clone(),
            )),
        };

        dialog
            .button(
                Button::new("workspace-dialog-cancel", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.dismiss(cx))),
            )
            .button(
                Button::new("workspace-dialog-confirm", confirm_label)
                    .size(ButtonSize::Default)
                    .map(|button| {
                        // Deleting is tinted with its severity, as in the
                        // confirm dialog, rather than given the accent.
                        if deleting {
                            button
                                .style(ButtonStyle::Tinted(TintColor::Error))
                                .color(Color::Error)
                        } else {
                            button.style(ButtonStyle::Primary)
                        }
                    })
                    .disabled(!can_confirm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx))),
            )
            .render(
                &self.focus_handle,
                "WorkspaceDialog",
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
    fn a_name_is_trimmed_and_a_blank_one_refused() {
        assert_eq!(entered_name("  Client work "), Some("Client work".into()));
        assert_eq!(entered_name("   "), None);
        assert_eq!(entered_name(""), None);
    }
}
