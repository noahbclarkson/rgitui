use gpui::prelude::*;
use gpui::{div, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Render, Window};
use rgitui_i18n::{key, t};
use rgitui_ui::{Button, ButtonSize, ButtonStyle, IconName, TextInput, TextInputEvent};

use crate::dialog_frame::{context_line, field, field_note, Dialog, DIALOG_WIDTH_WIDE};
use crate::CommandId;

/// Events emitted by the commit message dialog.
#[derive(Debug, Clone)]
pub enum CommitMessageDialogEvent {
    ChangeMessage { oid: git2::Oid, message: String },
    Dismissed,
}

/// A modal dialog for rewriting the message of an unpushed commit.
pub struct CommitMessageDialog {
    editor: Entity<TextInput>,
    oid: Option<git2::Oid>,
    original: String,
    summary: String,
    visible: bool,
    /// Set when the dialog is shown so the next render focuses the message.
    pending_focus: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<CommitMessageDialogEvent> for CommitMessageDialog {}

impl CommitMessageDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut input = TextInput::new(cx).multiline();
            input.set_placeholder_message(key!("commit_message_dialog.placeholder"));
            input.set_line_limits(4, 12);
            input
        });
        cx.subscribe(
            &editor,
            |_this: &mut Self, _, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Changed(_)) {
                    cx.notify();
                }
            },
        )
        .detach();

        Self {
            editor,
            oid: None,
            original: String::new(),
            summary: String::new(),
            visible: false,
            pending_focus: false,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Show the dialog for `oid`, prefilled with `message`.
    pub fn show_visible(
        &mut self,
        oid: git2::Oid,
        message: String,
        summary: String,
        cx: &mut Context<Self>,
    ) {
        let message = message.trim_end().to_string();
        self.oid = Some(oid);
        self.original = message.clone();
        self.summary = summary;
        self.editor
            .update(cx, |editor, cx| editor.set_text(message, cx));
        self.visible = true;
        self.pending_focus = true;
        cx.notify();
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.oid = None;
        self.original.clear();
        self.summary.clear();
        self.editor.update(cx, |editor, cx| editor.clear(cx));
        cx.emit(CommitMessageDialogEvent::Dismissed);
        cx.notify();
    }

    fn try_confirm(&mut self, cx: &mut Context<Self>) {
        let Some(oid) = self.oid else {
            return;
        };
        let message = self.editor.read(cx).text().trim().to_string();
        if message.is_empty() || message == self.original {
            return;
        }
        self.visible = false;
        self.oid = None;
        self.original.clear();
        self.summary.clear();
        self.editor.update(cx, |editor, cx| editor.clear(cx));
        cx.emit(CommitMessageDialogEvent::ChangeMessage { oid, message });
        cx.notify();
    }

    /// Runs a keyboard command scoped to `CommitMessageDialog`.
    ///
    /// Enter is left to the multi-line field so it inserts a line break.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            _ => cx.propagate(),
        }
    }
}

impl Render for CommitMessageDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(oid) = self.oid.filter(|_| self.visible) else {
            return div().id("commit-message-dialog").into_any_element();
        };

        if self.pending_focus {
            self.pending_focus = false;
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }

        let text = self.editor.read(cx).text();
        let trimmed = text.trim();
        let can_change = !trimmed.is_empty() && trimmed != self.original;
        let short = oid.to_string()[..7].to_string();
        let commit: gpui::SharedString = if self.summary.trim().is_empty() {
            short.into()
        } else {
            t!(
                "commit_message_dialog.commit_value",
                commit = short,
                subject = self.summary.clone()
            )
        };

        Dialog::new("commit-message-dialog", t!("commit_message_dialog.title"))
            .icon(IconName::Edit)
            .width(DIALOG_WIDTH_WIDE)
            .child(context_line(
                t!("commit_message_dialog.commit"),
                IconName::GitCommit,
                commit,
            ))
            .child(
                field(t!("commit_message_dialog.message"), self.editor.clone())
                    .child(field_note(Some(t!("commit_message_dialog.hint")), None)),
            )
            .button(
                Button::new("cancel-commit-message", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dismiss(cx);
                    })),
            )
            .button(
                Button::new(
                    "confirm-commit-message",
                    t!("commit_message_dialog.confirm"),
                )
                .size(ButtonSize::Default)
                .style(ButtonStyle::Primary)
                .disabled(!can_change)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.try_confirm(cx);
                })),
            )
            .render(
                &self.focus_handle,
                "CommitMessageDialog",
                &["Menu"],
                Self::dispatch_command,
                Self::dismiss,
                cx,
            )
    }
}
