use gpui::prelude::*;
use gpui::{div, px, App, Hsla, SharedString, Window};
use rgitui_theme::palette::{text_on_own_tint, CHIP_TINT_ALPHA};
use rgitui_theme::{ActiveTheme, Color, StyledExt};

use crate::{Icon, IconName, IconSize, Label, LabelSize};

/// A small chip for a value that *is* data — a branch, tag or remote ref.
///
/// Not for counts or states that a plain muted label can carry; a row of
/// pills competes with the content it annotates.
#[derive(IntoElement)]
pub struct Badge {
    text: SharedString,
    color: Color,
    italic: bool,
    bold: bool,
    muted: bool,
    prefix: Option<SharedString>,
    icon: Option<IconName>,
    compact: bool,
}

impl Badge {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            color: Color::Accent,
            italic: false,
            bold: false,
            muted: false,
            prefix: None,
            icon: None,
            compact: false,
        }
    }

    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    pub fn italic(mut self) -> Self {
        self.italic = true;
        self
    }

    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    /// A neutral chip: default text on the quiet element background, for a
    /// ref that should be findable but not draw the eye.
    pub fn muted(mut self) -> Self {
        self.muted = true;
        self
    }

    pub fn prefix(mut self, prefix: impl Into<SharedString>) -> Self {
        self.prefix = Some(prefix.into());
        self
    }

    /// A leading 12px icon saying what kind of value this is (local branch,
    /// remote branch, tag), so the kind does not rest on colour alone.
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Reduce chip height and horizontal padding for dense ref-label rows.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }
}

impl RenderOnce for Badge {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (color, bg) = if self.muted {
            (Color::Muted, cx.colors().ghost_element_hover)
        } else {
            let color = self.color.color(cx);
            (
                Color::Custom(text_on_own_tint(color, cx.colors())),
                Hsla {
                    a: CHIP_TINT_ALPHA,
                    ..color
                },
            )
        };

        // The tint already marks the chip; regular weight keeps a row of refs
        // from shouting over the commit message beside it.
        let weight = if self.bold {
            gpui::FontWeight::BOLD
        } else {
            gpui::FontWeight::MEDIUM
        };

        let mut label = Label::new(self.text)
            .size(LabelSize::XSmall)
            .weight(weight)
            .color(color)
            .truncate();

        if self.italic {
            label = label.italic();
        }

        div()
            .h_flex()
            .gap(px(2.))
            .px(if self.compact { px(4.) } else { px(6.) })
            .h(rgitui_theme::rems_from_px(if self.compact {
                18.
            } else {
                20.
            }))
            .rounded_small()
            .bg(bg)
            .overflow_x_hidden()
            .when_some(self.icon, |chip, icon| {
                chip.child(Icon::new(icon).size(IconSize::XSmall).color(color))
            })
            .when_some(self.prefix, |chip, prefix| {
                chip.child(Label::new(prefix).size(LabelSize::XSmall).color(color))
            })
            .child(label)
    }
}
