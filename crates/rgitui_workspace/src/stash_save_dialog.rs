//! Dialog for creating a stash with an optional message.
//!
//! Triggered by toolbar Stash button or Ctrl+Alt+S. Provides an optional message
//! field; pressing Enter with an empty field creates `git stash push` (default "WIP" message).
//! A checkbox takes untracked files into the stash as well, as
//! `git stash push --include-untracked` does.

use gpui::prelude::*;
use gpui::{div, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Render, Window};
use rgitui_i18n::{key, t};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, CheckState, Checkbox, IconName, TextInput, TextInputEvent,
};

use crate::dialog_frame::{field, field_note, Dialog};
use crate::CommandId;

/// The longest stash message accepted, in characters.
const MAX_MESSAGE_CHARS: usize = 500;

/// Events emitted by the stash save dialog.
#[derive(Debug, Clone, PartialEq)]
pub enum StashSaveDialogEvent {
    /// Create a stash with the given message (None = default "WIP" message).
    CreateStash {
        message: Option<String>,
        /// Take untracked files into the stash too.
        include_untracked: bool,
    },
    Dismissed,
}

/// A modal dialog for creating a stash with an optional message.
pub struct StashSaveDialog {
    editor: Entity<TextInput>,
    /// Whether the message is over [`MAX_MESSAGE_CHARS`]; translated when drawn.
    message_too_long: bool,
    /// Whether untracked files go into the stash as well. Kept between
    /// openings, as a preference is.
    include_untracked: bool,
    visible: bool,
    /// Set when the dialog is shown so the next render focuses the message
    /// field. Lets us focus from call sites that have no `Window` (command
    /// palette, toolbar) without leaving the user to click in first.
    pending_focus: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<StashSaveDialogEvent> for StashSaveDialog {}

impl StashSaveDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("stash_dialog.placeholder"));
            ti
        });

        let focus_handle = cx.focus_handle();

        cx.subscribe(
            &editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit => {
                    this.try_create(cx);
                }
                TextInputEvent::Blurred => {}
                TextInputEvent::Changed(text) => {
                    this.message_too_long = Self::is_too_long(text);
                    cx.notify();
                }
            },
        )
        .detach();

        Self {
            editor,
            message_too_long: false,
            include_untracked: false,
            visible: false,
            pending_focus: false,
            focus_handle,
        }
    }

    /// Show the dialog and focus the message field on the next render.
    pub fn show_visible(&mut self, cx: &mut Context<Self>) {
        self.visible = true;
        self.pending_focus = true;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.message_too_long = false;
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.message_too_long = false;
        cx.emit(StashSaveDialogEvent::Dismissed);
        cx.notify();
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    fn try_create(&mut self, cx: &mut Context<Self>) {
        let message_text = self.editor.read(cx).text();
        if Self::is_too_long(message_text) {
            self.message_too_long = true;
            cx.notify();
            return;
        }
        let message = if message_text.trim().is_empty() {
            None
        } else {
            Some(message_text.trim().to_string())
        };
        self.visible = false;
        self.editor.update(cx, |e, cx| e.clear(cx));
        self.message_too_long = false;
        cx.emit(StashSaveDialogEvent::CreateStash {
            message,
            include_untracked: self.include_untracked,
        });
        cx.notify();
    }

    fn toggle_include_untracked(&mut self, cx: &mut Context<Self>) {
        self.include_untracked = !self.include_untracked;
        cx.notify();
    }

    /// Runs a keyboard command scoped to `StashSaveDialog`.
    ///
    /// Enter is not handled here: it is propagated so the focused field's own
    /// submission fires exactly once.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            _ => cx.propagate(),
        }
    }

    fn is_too_long(message: &str) -> bool {
        message.chars().count() > MAX_MESSAGE_CHARS
    }
}

impl Render for StashSaveDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("stash-save-dialog").into_any_element();
        }

        if self.pending_focus {
            self.pending_focus = false;
            self.editor.update(cx, |e, cx| e.focus(window, cx));
        }

        let error = self
            .message_too_long
            .then(|| t!("stash_dialog.too_long", max = MAX_MESSAGE_CHARS.to_string()));

        Dialog::new("stash-save-dialog", t!("stash_dialog.title"))
            .icon(IconName::Stash)
            .child(
                field(t!("stash_dialog.message"), self.editor.clone())
                    .child(field_note(Some(t!("stash_dialog.message_hint")), error)),
            )
            .child(
                Checkbox::new(
                    "stash-include-untracked",
                    if self.include_untracked {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    },
                )
                .label(t!("stash_dialog.include_untracked"))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.toggle_include_untracked(cx);
                })),
            )
            .button(
                Button::new("stash-save-cancel", t!("common.cancel"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Subtle)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dismiss(cx);
                    })),
            )
            .button(
                Button::new("stash-save-confirm", t!("stash_dialog.confirm"))
                    .size(ButtonSize::Default)
                    .style(ButtonStyle::Primary)
                    .disabled(self.message_too_long)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.try_create(cx);
                    })),
            )
            .render(
                &self.focus_handle,
                "StashSaveDialog",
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
    fn stash_save_dialog_event_debug() {
        let event = StashSaveDialogEvent::Dismissed;
        assert!(format!("{:?}", event).contains("Dismissed"));

        let event = StashSaveDialogEvent::CreateStash {
            message: None,
            include_untracked: false,
        };
        assert!(format!("{:?}", event).contains("CreateStash"));

        let event = StashSaveDialogEvent::CreateStash {
            message: Some("my stash".to_string()),
            include_untracked: true,
        };
        assert!(format!("{:?}", event).contains("CreateStash"));
        assert!(format!("{:?}", event).contains("my stash"));
    }

    #[test]
    fn stash_save_dialog_event_clone_eq() {
        let event = StashSaveDialogEvent::CreateStash {
            message: Some("test".to_string()),
            include_untracked: false,
        };
        let clone = event.clone();
        assert_eq!(event, clone);

        let event = StashSaveDialogEvent::Dismissed;
        assert_eq!(event, event.clone());
    }

    #[test]
    fn empty_and_ordinary_messages_are_accepted() {
        for message in ["", "   ", "WIP: feature", "fix bug #123", "中文 stash"] {
            assert!(!StashSaveDialog::is_too_long(message), "{message}");
        }
    }

    #[test]
    fn the_limit_counts_characters_not_bytes() {
        assert!(!StashSaveDialog::is_too_long(
            &"x".repeat(MAX_MESSAGE_CHARS)
        ));
        assert!(StashSaveDialog::is_too_long(
            &"x".repeat(MAX_MESSAGE_CHARS + 1)
        ));
        assert!(!StashSaveDialog::is_too_long(
            &"中".repeat(MAX_MESSAGE_CHARS)
        ));
    }
}

#[cfg(test)]
mod view_tests {
    use gpui::prelude::*;
    use gpui::{div, point, px, Context, Entity, MouseButton, Render, Window};
    use rgitui_test_support::ViewTest;

    use super::{StashSaveDialog, StashSaveDialogEvent};

    /// The dialog mounted the way the workspace mounts it: under a root that
    /// carries the `Workspace` key context the shipped Escape binding needs.
    struct Host {
        dialog: Entity<StashSaveDialog>,
        events: Vec<StashSaveDialogEvent>,
    }

    impl Host {
        fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
            rgitui_settings::init_test(cx);
            let bindings = crate::keymap::loader::load_from_content("", cx).bindings;
            cx.bind_keys(bindings);
            let dialog = cx.new(StashSaveDialog::new);
            dialog.update(cx, |dialog, cx| dialog.show_visible(cx));
            cx.subscribe(&dialog, |host: &mut Self, _, event, _| {
                host.events.push(event.clone());
            })
            .detach();
            Self {
                dialog,
                events: Vec::new(),
            }
        }
    }

    /// Ticking the box takes untracked files along; the choice is kept for
    /// the next stash, as a preference is.
    #[test]
    fn the_untracked_choice_goes_with_the_stash() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        host.update(|host, _, cx| {
            host.dialog.update(cx, |dialog, cx| {
                dialog.toggle_include_untracked(cx);
                dialog.try_create(cx);
                dialog.show_visible(cx);
                dialog.try_create(cx);
            });
        });
        let events = host.read(|host, _| host.events.clone());
        assert_eq!(
            events,
            [
                StashSaveDialogEvent::CreateStash {
                    message: None,
                    include_untracked: true,
                },
                StashSaveDialogEvent::CreateStash {
                    message: None,
                    include_untracked: true,
                },
            ]
        );
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .key_context("Workspace")
                .size_full()
                .relative()
                .child(self.dialog.clone())
        }
    }

    fn is_open(host: &ViewTest<Host>) -> bool {
        host.read(|host, cx| host.dialog.read(cx).is_visible())
    }

    /// The field took focus inside the card, so Escape reaches the card's
    /// handler. Before the shared frame the field sat outside the card and
    /// Escape did nothing: the dialog could not be closed from the keyboard.
    #[test]
    fn escape_closes_the_dialog() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        assert!(is_open(&host));

        host.simulate_keystroke("escape");

        assert!(!is_open(&host));
    }

    #[test]
    fn typing_goes_into_the_message_field() {
        let mut host = ViewTest::open(Host::new);
        host.draw();

        host.simulate_input("wip");

        let text = host.read(|host, cx| host.dialog.read(cx).editor.read(cx).text().to_string());
        assert_eq!(text, "wip");
    }

    /// A press inside the card keeps the dialog open; one on the backdrop
    /// around it closes it.
    #[test]
    fn only_a_press_outside_the_card_dismisses() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        let size = host.update(|_, window, _| window.viewport_size());
        let middle = point(size.width / 2., size.height / 2.);

        host.simulate_click(middle, MouseButton::Left);
        assert!(is_open(&host), "a press inside the card closed the dialog");

        host.simulate_click(point(px(4.), px(4.)), MouseButton::Left);
        assert!(!is_open(&host));
    }
}
