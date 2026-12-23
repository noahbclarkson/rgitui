use gpui::prelude::*;
use gpui::{div, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Render, Window};
use rgitui_i18n::{key, t};
use rgitui_ui::{Button, ButtonSize, ButtonStyle, IconName, TextInput, TextInputEvent};

use crate::dialog_frame::{field, field_note, Dialog};
use crate::ref_name::{self, NameProblem, RefKind};
use crate::CommandId;

/// Events emitted by the tag creation dialog.
#[derive(Debug, Clone)]
pub enum TagDialogEvent {
    CreateTag { name: String, target_oid: git2::Oid },
    Dismissed,
}

/// A modal dialog for creating a new Git tag at a specific commit.
pub struct TagDialog {
    editor: Entity<TextInput>,
    target_oid: Option<git2::Oid>,
    target_sha_short: String,
    /// The commit's subject, where it is known.
    target_summary: Option<String>,
    error: Option<NameProblem>,
    /// Names already used by refs of this kind in the repository, so a
    /// clash is caught in the dialog rather than reported by git after it
    /// closes.
    taken: Vec<String>,
    visible: bool,
    /// Set when the dialog is shown so the next render focuses the tag-name
    /// field. Lets us focus from call sites that have no `Window` (commit
    /// context menu, command palette) without leaving the user to click in
    /// first.
    pending_focus: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<TagDialogEvent> for TagDialog {}

impl TagDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("tag_dialog.placeholder"));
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
                    let problem = ref_name::live_problem(text, RefKind::Tag, &this.taken);
                    this.set_error(problem, cx);
                    cx.notify();
                }
            },
        )
        .detach();

        Self {
            editor,
            target_oid: None,
            target_sha_short: String::new(),
            target_summary: None,
            error: None,
            taken: Vec::new(),
            visible: false,
            pending_focus: false,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Show the dialog for creating a tag at the given commit, naming it by
    /// its subject too when `summary` is given.
    pub fn show_visible(
        &mut self,
        target_oid: git2::Oid,
        summary: Option<String>,
        taken: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.taken = taken;
        self.visible = true;
        self.pending_focus = true;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.set_error(None, cx);
        self.target_sha_short = target_oid.to_string()[..7].to_string();
        self.target_summary = summary.filter(|summary| !summary.trim().is_empty());
        self.target_oid = Some(target_oid);
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.set_error(None, cx);
        self.target_oid = None;
        cx.emit(TagDialogEvent::Dismissed);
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
        let tag_name = self.editor.read(cx).text().to_string();
        if let Err(error) = ref_name::check_name(&tag_name, RefKind::Tag, &self.taken) {
            self.set_error(Some(error), cx);
            cx.notify();
            return;
        }

        if let Some(oid) = self.target_oid {
            self.visible = false;
            self.editor.update(cx, |e, cx| e.clear(cx));
            self.set_error(None, cx);
            self.target_oid = None;
            cx.emit(TagDialogEvent::CreateTag {
                name: tag_name,
                target_oid: oid,
            });
            cx.notify();
        }
    }

    /// Runs a keyboard command scoped to `TagDialog`.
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

impl Render for TagDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("tag-dialog").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            self.editor.update(cx, |e, cx| e.focus(window, cx));
        }

        let can_create = !self.editor.read(cx).is_empty() && self.error.is_none();

        Dialog::new("tag-dialog", t!("tag_dialog.title"))
            .icon(IconName::Tag)
            .child(
                field(t!("tag_dialog.name"), self.editor.clone()).child(field_note(
                    Some(match &self.target_summary {
                        Some(summary) => t!(
                            "tag_dialog.at_commit_subject",
                            commit = self.target_sha_short,
                            subject = summary
                        ),
                        None => t!("tag_dialog.at_commit_ref", commit = self.target_sha_short),
                    }),
                    self.error.as_ref().map(NameProblem::message),
                )),
            )
            .button(
                Button::new("cancel-tag", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dismiss(cx);
                    })),
            )
            .button(
                Button::new("create-tag", t!("common.create"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Primary)
                    .disabled(!can_create)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.try_create(cx);
                    })),
            )
            .render(
                &self.focus_handle,
                "TagDialog",
                &["Menu"],
                Self::dispatch_command,
                Self::dismiss,
                cx,
            )
    }
}
