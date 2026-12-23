use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{
    div, px, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, Render,
    SharedString, Window,
};
use rgitui_i18n::{key, t};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, IconName, Spinner, SpinnerSize, TextInput, TextInputEvent,
};

use crate::dialog_frame::{field, field_note, Dialog, DIALOG_WIDTH_WIDE};
use crate::folder_picker::{pick_folder, typed_path, FolderPick};
use crate::CommandId;

#[derive(Debug, Clone)]
pub enum RepoCloneEvent {
    CloneRepo { url: String, path: PathBuf },
    Dismissed,
}

pub struct RepoCloneDialog {
    visible: bool,
    url_editor: Entity<TextInput>,
    path_editor: Entity<TextInput>,
    focus_handle: FocusHandle,
    /// Set when the dialog is shown so the next render focuses the URL field.
    /// Lets us focus from call sites that have no `Window` without leaving the
    /// user to click in first.
    pending_focus: bool,
    /// True between submitting a clone and its completion. Keeps the dialog open
    /// in a loading state and guards against double-submits.
    cloning: bool,
    /// Set when the last clone attempt failed, so the user can fix the URL/path
    /// and retry without re-entering everything.
    error: Option<String>,
    /// Browse found no folder dialog to show.
    no_folder_dialog: bool,
}

impl RepoCloneDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let url_editor = cx.new(|cx| {
            let mut input = TextInput::new(cx);
            input.set_placeholder_message(key!("clone_dialog.url.placeholder"));
            input
        });
        let path_editor = cx.new(|cx| {
            let mut input = TextInput::new(cx);
            input.set_placeholder_message(key!("clone_dialog.path.placeholder"));
            input
        });

        cx.subscribe(
            &url_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submit) {
                    this.clone_repo(cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &path_editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submit) {
                    this.clone_repo(cx);
                }
            },
        )
        .detach();

        Self {
            visible: false,
            url_editor,
            path_editor,
            focus_handle: cx.focus_handle(),
            pending_focus: false,
            cloning: false,
            error: None,
            no_folder_dialog: false,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn show_visible(&mut self, default_path: Option<String>, cx: &mut Context<Self>) {
        self.visible = true;
        self.pending_focus = true;
        self.cloning = false;
        self.error = None;
        self.no_folder_dialog = false;
        self.url_editor.update(cx, |e, cx| e.clear(cx));

        self.path_editor.update(cx, |e, cx| {
            if let Some(path) = default_path {
                e.set_text(path, cx);
            } else {
                e.clear(cx);
            }
        });

        cx.notify();
    }

    pub fn hide(&mut self, cx: &mut Context<Self>) {
        if self.visible {
            self.visible = false;
            // Dismissing while a clone is in flight stops us from reopening the
            // dialog when that clone later reports back (the toast still informs).
            self.cloning = false;
            self.error = None;
            cx.emit(RepoCloneEvent::Dismissed);
            cx.notify();
        }
    }

    fn clone_repo(&mut self, cx: &mut Context<Self>) {
        if self.cloning {
            return;
        }
        let url = self.url_editor.read(cx).text().trim().to_string();
        let path = self.path_editor.read(cx).text().trim().to_string();

        if url.is_empty() || path.is_empty() {
            return;
        }

        // Stay open in a loading state; the workspace runs the clone and calls
        // `on_clone_finished` with the outcome.
        let path_buf = typed_path(&path);
        self.cloning = true;
        self.error = None;
        cx.emit(RepoCloneEvent::CloneRepo {
            url,
            path: path_buf,
        });
        cx.notify();
    }

    /// Report the outcome of the clone started by `clone_repo`. On success the
    /// dialog closes (the cloned repo is now loaded); on failure it stays open
    /// and shows the error so the user can fix the URL/path and retry.
    pub fn on_clone_finished(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        if !self.cloning {
            // Dismissed while in flight — the outcome was already surfaced via toast.
            return;
        }
        self.cloning = false;
        match result {
            Ok(()) => {
                self.visible = false;
                self.error = None;
            }
            Err(message) => {
                self.error = Some(message);
            }
        }
        cx.notify();
    }

    fn browse_path(&mut self, cx: &mut Context<Self>) {
        let current_url = self.url_editor.read(cx).text().to_string();
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let folder = match pick_folder(t!("clone_dialog.browse_title")).await {
                FolderPick::Picked(folder) => folder,
                FolderPick::Cancelled => return,
                FolderPick::Unavailable => {
                    this.update(cx, |this, cx| {
                        this.no_folder_dialog = true;
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let destination = match repo_name_from_url(&current_url) {
                Some(name) => folder.join(name),
                None => folder,
            };
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.path_editor.update(cx, |e, cx| {
                        e.set_text(destination.to_string_lossy().into_owned(), cx);
                    });
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Runs a keyboard command scoped to `RepoCloneDialog`.
    ///
    /// Enter is not handled here: it is propagated so the focused field's own
    /// submission fires exactly once.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.hide(cx),
            _ => cx.propagate(),
        }
    }
}

impl EventEmitter<RepoCloneEvent> for RepoCloneDialog {}

fn repo_name_from_url(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let last = trimmed
        .rsplit_once(['/', ':'])
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let name = last.strip_suffix(".git").unwrap_or(last);
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

impl Render for RepoCloneDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("repo-clone-dialog-hidden").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            self.url_editor.update(cx, |e, cx| e.focus(window, cx));
        }

        let can_clone = !self.url_editor.read(cx).text().trim().is_empty()
            && !self.path_editor.read(cx).text().trim().is_empty();
        let tab_order = vec![
            self.url_editor.focus_handle(cx),
            self.path_editor.focus_handle(cx),
        ];

        let path_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(self.path_editor.clone()))
            .child(
                Button::new("browse-path", t!("common.browse"))
                    .style(ButtonStyle::Subtle)
                    .icon(IconName::Folder)
                    .disabled(self.cloning)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.browse_path(cx);
                    })),
            );

        // While the clone runs the dialog stays open and says so in place; a
        // failure lands in the same slot, so the user fixes the URL or the
        // path and presses Enter again without retyping anything.
        let status = if self.cloning {
            div()
                .min_h(px(18.))
                .child(
                    Spinner::new()
                        .size(SpinnerSize::Small)
                        .label(t!("clone_dialog.cloning")),
                )
                .into_any_element()
        } else {
            field_note(
                if self.no_folder_dialog {
                    Some(t!("folder_picker.unavailable"))
                } else {
                    (!can_clone).then(|| t!("clone_dialog.hint"))
                },
                self.error.clone().map(SharedString::from),
            )
            .into_any_element()
        };

        Dialog::new("repo-clone-dialog", t!("clone_dialog.title"))
            .icon(IconName::ArrowDown)
            .width(DIALOG_WIDTH_WIDE)
            .tab_order(tab_order)
            .child(field(t!("clone_dialog.url"), self.url_editor.clone()))
            .child(field(t!("clone_dialog.path"), path_row))
            .child(status)
            .button(
                Button::new("cancel", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.hide(cx);
                    })),
            )
            .button(
                Button::new("clone", t!("common.clone"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Primary)
                    .disabled(!can_clone || self.cloning)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.clone_repo(cx);
                    })),
            )
            .render(
                &self.focus_handle,
                "RepoCloneDialog",
                &["Menu"],
                Self::dispatch_command,
                Self::hide,
                cx,
            )
    }
}

#[cfg(test)]
mod tests {
    use super::repo_name_from_url;

    #[test]
    fn https_url_with_git_suffix() {
        assert_eq!(
            repo_name_from_url("https://github.com/user/repo.git"),
            Some("repo".to_string())
        );
    }

    #[test]
    fn https_url_without_git_suffix() {
        assert_eq!(
            repo_name_from_url("https://github.com/user/repo"),
            Some("repo".to_string())
        );
    }

    #[test]
    fn https_url_trailing_slash() {
        assert_eq!(
            repo_name_from_url("https://github.com/user/repo/"),
            Some("repo".to_string())
        );
    }

    #[test]
    fn scp_style_ssh_url() {
        assert_eq!(
            repo_name_from_url("git@github.com:user/repo.git"),
            Some("repo".to_string())
        );
    }

    #[test]
    fn ssh_url_scheme() {
        assert_eq!(
            repo_name_from_url("ssh://git@github.com/user/repo.git"),
            Some("repo".to_string())
        );
    }

    #[test]
    fn empty_url_returns_none() {
        assert_eq!(repo_name_from_url(""), None);
        assert_eq!(repo_name_from_url("   "), None);
    }

    #[test]
    fn bare_repo_name() {
        assert_eq!(repo_name_from_url("repo.git"), Some("repo".to_string()));
    }
}
