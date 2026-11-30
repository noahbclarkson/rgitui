use gpui::prelude::*;
use gpui::{div, px, App, ClickEvent, ElementId, SharedString, Window};
use rgitui_theme::{ActiveTheme, Color, StyledExt};

use crate::{ButtonSize, Icon, IconButton, IconName, IconSize, Label, LabelSize, Tooltip};

/// Lines of message a toast shows before it ends in an ellipsis.
const MESSAGE_MAX_LINES: usize = 4;

/// Whether `message` could need more than [`MESSAGE_MAX_LINES`] lines in a
/// toast, so the full text should be offered in a tooltip. Errs towards yes:
/// roughly 50 characters fit on a toast line, and every explicit line break
/// starts a new one. A short message gets no tooltip that only repeats it.
fn message_may_clamp(message: &str) -> bool {
    const CHARS_PER_LINE: usize = 50;
    let lines: usize = message
        .lines()
        .map(|line| line.chars().count().div_ceil(CHARS_PER_LINE).max(1))
        .sum();
    lines > MESSAGE_MAX_LINES
}

/// The severity level of a toast notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Success,
    Error,
    Warning,
    Info,
}

impl ToastLevel {
    pub fn color(&self) -> Color {
        match self {
            ToastLevel::Success => Color::Success,
            ToastLevel::Error => Color::Error,
            ToastLevel::Warning => Color::Warning,
            ToastLevel::Info => Color::Info,
        }
    }

    pub fn icon(&self) -> IconName {
        match self {
            ToastLevel::Success => IconName::CheckCircle,
            ToastLevel::Error => IconName::XCircle,
            ToastLevel::Warning => IconName::AlertTriangle,
            ToastLevel::Info => IconName::Info,
        }
    }

    /// How long a toast of this level stays on screen, or `None` when it must
    /// wait to be dismissed.
    ///
    /// A single hardcoded three seconds meant errors vanished before they
    /// could be read, and a "Generating..." notice expired mid-operation on a
    /// tool-calling generation that runs 30s or more.
    pub fn auto_dismiss_after(&self) -> Option<std::time::Duration> {
        match self {
            ToastLevel::Success | ToastLevel::Info => Some(std::time::Duration::from_secs(3)),
            ToastLevel::Warning => Some(std::time::Duration::from_secs(6)),
            // Sticky. An error the user never saw is an error they cannot act
            // on.
            ToastLevel::Error => None,
        }
    }
}

/// A compact toast notification pill component.
///
/// Renders as a small rounded pill with an icon and message text,
/// styled according to the notification level.
#[derive(IntoElement)]
pub struct Toast {
    id: ElementId,
    message: SharedString,
    level: ToastLevel,
    on_dismiss: Option<crate::ClickHandler>,
    action: Option<(SharedString, crate::ClickHandler)>,
}

impl Toast {
    pub fn new(
        id: impl Into<ElementId>,
        message: impl Into<SharedString>,
        level: ToastLevel,
    ) -> Self {
        Self {
            id: id.into(),
            message: message.into(),
            level,
            on_dismiss: None,
            action: None,
        }
    }

    /// Attach a single action, rendered as a button beside the message.
    ///
    /// This is what lets an error carry `[Open Settings]` or `[Retry]` rather
    /// than telling the user what went wrong and leaving them to find the fix.
    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.action = Some((label.into(), Box::new(handler)));
        self
    }

    /// Attach a dismiss handler. When set, the toast renders a close button
    /// that invokes this handler on click.
    pub fn on_dismiss(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_dismiss = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Toast {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let status = cx.status();
        let level_color = self.level.color();

        let accent = match self.level {
            ToastLevel::Success => status.success,
            ToastLevel::Error => status.error,
            ToastLevel::Warning => status.warning,
            ToastLevel::Info => status.info,
        };

        // Severity is carried by the icon's shape (check, cross, triangle,
        // info) and the edge bar; the message itself stays in the default text
        // colour so it reads first.
        div()
            .id(self.id)
            .flex()
            .flex_row()
            .items_stretch()
            .elevation_3(cx)
            .overflow_hidden()
            .child(div().flex_shrink_0().w(px(3.)).bg(accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_flex()
                    .gap_2()
                    .pl_2()
                    .pr_1()
                    .py_1p5()
                    .child(
                        Icon::new(self.level.icon())
                            .size(IconSize::Small)
                            .color(level_color),
                    )
                    // A long git error is clamped to four lines so the toast
                    // stays a notification; the full text is in the tooltip
                    // (and error toasts carry a Copy action).
                    .child(
                        div()
                            .id("toast-message")
                            .flex_1()
                            .min_w_0()
                            .line_clamp(MESSAGE_MAX_LINES)
                            .when(message_may_clamp(&self.message), |message| {
                                message.tooltip(Tooltip::text(self.message.clone()))
                            })
                            .child(
                                Label::new(self.message)
                                    .size(LabelSize::Small)
                                    .color(Color::Default),
                            ),
                    )
                    .when_some(self.action, |this, (label, on_click)| {
                        this.child(
                            crate::Button::new("toast-action", label)
                                .style(crate::ButtonStyle::Subtle)
                                .size(ButtonSize::Compact)
                                .color(level_color)
                                .on_click(on_click),
                        )
                    })
                    .when_some(self.on_dismiss, |this, on_dismiss| {
                        this.child(
                            IconButton::new("toast-dismiss", IconName::X)
                                .size(ButtonSize::Compact)
                                .color(Color::Muted)
                                .tooltip(rgitui_i18n::t!("common.dismiss"))
                                .on_click(on_dismiss),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_one_line_message_is_not_offered_again_in_a_tooltip() {
        assert!(!message_may_clamp("Pushed feat/polish-pass to origin"));
    }

    #[test]
    fn a_long_git_error_is_offered_in_full() {
        let error = "error: failed to push some refs to 'origin'
                     hint: Updates were rejected because the tip of your current branch is behind
                     hint: its remote counterpart. Integrate the remote changes (e.g.
                     hint: 'git pull ...') before pushing again.";
        assert!(message_may_clamp(error));
    }

    #[test]
    fn many_short_lines_count_as_lines() {
        assert!(message_may_clamp(
            "a
b
c
d
e"
        ));
        assert!(!message_may_clamp(
            "a
b
c
d"
        ));
    }
}
