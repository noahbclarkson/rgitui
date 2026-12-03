use gpui::prelude::*;
use gpui::{div, rems, App, FontWeight, Rems, SharedString, Window};
use rgitui_theme::Color;

/// Label sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LabelSize {
    XSmall,
    Small,
    #[default]
    Default,
    Large,
}

/// What a piece of text is, which decides its size and weight. Prefer a role
/// to a raw [`LabelSize`]: the roles are the app's type scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelRole {
    /// Metadata, hints, counts, column headers: 12px.
    Caption,
    /// Text that is read: list rows, field values, messages: 14px.
    Body,
    /// The name of a dialog, card or section: 15px semibold.
    Title,
    /// The top of a page, such as a settings page: 18px semibold.
    Heading,
}

impl LabelRole {
    /// Text size in rems, which scale with the UI font size setting.
    pub fn size(self) -> Rems {
        match self {
            LabelRole::Caption => rems(0.75),
            LabelRole::Body => rems(0.875),
            LabelRole::Title => rems(0.9375),
            LabelRole::Heading => rems(1.125),
        }
    }

    pub fn weight(self) -> FontWeight {
        match self {
            LabelRole::Caption | LabelRole::Body => FontWeight::NORMAL,
            LabelRole::Title | LabelRole::Heading => FontWeight::SEMIBOLD,
        }
    }
}

/// A text label with semantic color and size support.
#[derive(IntoElement)]
pub struct Label {
    text: SharedString,
    color: Color,
    size: LabelSize,
    role: Option<LabelRole>,
    weight: Option<gpui::FontWeight>,
    strikethrough: bool,
    italic: bool,
    truncate: bool,
    truncate_start: bool,
    single_line: bool,
}

impl Label {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            color: Color::Default,
            size: LabelSize::Default,
            role: None,
            weight: None,
            strikethrough: false,
            italic: false,
            truncate: false,
            truncate_start: false,
            single_line: false,
        }
    }

    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    pub fn size(mut self, size: LabelSize) -> Self {
        self.size = size;
        self
    }

    /// Size and weight the label for what it is. An explicit
    /// [`Label::weight`] still wins over the role's weight.
    pub fn role(mut self, role: LabelRole) -> Self {
        self.role = Some(role);
        self
    }

    /// Shorthand for [`LabelRole::Caption`].
    pub fn caption(self) -> Self {
        self.role(LabelRole::Caption)
    }

    /// Shorthand for [`LabelRole::Body`].
    pub fn body(self) -> Self {
        self.role(LabelRole::Body)
    }

    /// Shorthand for [`LabelRole::Title`].
    pub fn title(self) -> Self {
        self.role(LabelRole::Title)
    }

    /// Shorthand for [`LabelRole::Heading`].
    pub fn heading(self) -> Self {
        self.role(LabelRole::Heading)
    }

    pub fn weight(mut self, weight: gpui::FontWeight) -> Self {
        self.weight = Some(weight);
        self
    }

    pub fn strikethrough(mut self) -> Self {
        self.strikethrough = true;
        self
    }

    pub fn italic(mut self) -> Self {
        self.italic = true;
        self
    }

    /// Truncate with an ellipsis when the label is wider than its container.
    /// Give the parents `min_w_0()` so the label is allowed to shrink.
    pub fn truncate(mut self) -> Self {
        self.truncate = true;
        self
    }

    /// Truncate with a leading ellipsis, keeping the end of the text visible:
    /// for paths, where the file or folder name matters most. Give the parents
    /// `min_w_0()` so the label is allowed to shrink.
    pub fn truncate_start(mut self) -> Self {
        self.truncate_start = true;
        self
    }

    /// Never wrap: keep the text on one line at its natural width. For short
    /// values that must not break (shortcuts, counts, hashes).
    pub fn single_line(mut self) -> Self {
        self.single_line = true;
        self
    }
}

impl RenderOnce for Label {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let text_color = self.color.color(cx);

        let mut el = div().text_color(text_color);

        el = match (self.role, self.size) {
            (Some(role), _) => el.text_size(role.size()),
            (None, LabelSize::XSmall) => el.text_xs(),
            (None, LabelSize::Small) => el.text_sm(),
            (None, LabelSize::Default) => el,
            (None, LabelSize::Large) => el.text_lg(),
        };

        if let Some(weight) = self.weight.or(self.role.map(LabelRole::weight)) {
            el = el.font_weight(weight);
        }

        if self.italic {
            el = el.italic();
        }

        if self.strikethrough {
            el = el.line_through();
        }

        if self.truncate {
            el = el
                .min_w_0()
                .overflow_x_hidden()
                .whitespace_nowrap()
                .text_ellipsis();
        } else if self.truncate_start {
            el = el
                .min_w_0()
                .overflow_x_hidden()
                .whitespace_nowrap()
                .text_ellipsis_start();
        } else if self.single_line {
            el = el.whitespace_nowrap();
        }

        el.child(self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    #[test]
    fn roles_form_a_rising_scale_with_semibold_titles() {
        let rem = px(16.);
        let sizes: Vec<_> = [
            LabelRole::Caption,
            LabelRole::Body,
            LabelRole::Title,
            LabelRole::Heading,
        ]
        .map(|role| role.size().to_pixels(rem))
        .to_vec();
        assert!(sizes.windows(2).all(|pair| pair[0] < pair[1]), "{sizes:?}");
        assert_eq!(sizes[0], px(12.));
        assert_eq!(sizes[1], px(14.));
        assert_eq!(LabelRole::Title.weight(), FontWeight::SEMIBOLD);
        assert_eq!(LabelRole::Body.weight(), FontWeight::NORMAL);
    }
}
