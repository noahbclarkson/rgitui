use gpui::prelude::*;
use gpui::{div, px, svg, Animation, AnimationExt, App, SharedString, Transformation, Window};
use rgitui_theme::motion::LOADING_DELAY;
use rgitui_theme::{Color, StyledExt};
use std::time::Duration;

use crate::{IconName, Label, LabelSize};

/// What a spinner shows before it starts turning.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Delay {
    /// Turning from the first frame.
    None,
    /// Nothing, in reserved space, for [`LOADING_DELAY`].
    Hidden,
    /// The control's own icon, for [`LOADING_DELAY`]: a button whose icon
    /// becomes the spinner keeps its icon through a quick operation.
    Icon(IconName, Color),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpinnerSize {
    Small,
    #[default]
    Medium,
}

#[derive(IntoElement)]
pub struct Spinner {
    size: SpinnerSize,
    label: Option<SharedString>,
    delay: Delay,
}

impl Default for Spinner {
    fn default() -> Self {
        Self::new()
    }
}

impl Spinner {
    pub fn new() -> Self {
        Self {
            size: SpinnerSize::default(),
            label: None,
            delay: Delay::None,
        }
    }

    pub fn size(mut self, size: SpinnerSize) -> Self {
        self.size = size;
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Keeps the icon invisible for [`LOADING_DELAY`] after the spinner first
    /// renders, so work that finishes quickly never flashes it. The space is
    /// reserved from the start, so nothing moves when it appears.
    pub fn delayed(mut self) -> Self {
        self.delay = Delay::Hidden;
        self
    }

    /// Shows `icon` in `color` for [`LOADING_DELAY`], then starts turning:
    /// for a button that swaps its icon for a spinner while its operation
    /// runs, so an operation that is over in a moment never flashes one.
    pub fn delayed_from(mut self, icon: IconName, color: Color) -> Self {
        self.delay = Delay::Icon(icon, color);
        self
    }
}

/// One turn of the spinner.
const ROTATION: Duration = Duration::from_millis(1000);

/// How often the hidden icon re-checks whether its delay is over. Far below
/// the display rate, so a delayed spinner does not redraw the window every
/// frame while it is still invisible.
const DELAY_CHECKS_PER_SECOND: f32 = 20.0;

impl RenderOnce for Spinner {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (icon_size, label_size, gap) = match self.size {
            SpinnerSize::Small => (px(14.), LabelSize::XSmall, px(4.)),
            SpinnerSize::Medium => (px(18.), LabelSize::Small, px(6.)),
        };

        let text_color = Color::Accent.color(cx);

        let icon = svg()
            .path("icons/refresh-cw.svg")
            .size(icon_size)
            .text_color(text_color);
        let rotate = |icon: gpui::Svg, delta: f32| {
            icon.with_transformation(Transformation::rotate(gpui::percentage(delta)))
        };
        let waiting: Option<Box<dyn Fn(gpui::Svg) -> gpui::Svg>> = match self.delay {
            Delay::None => None,
            Delay::Hidden => Some(Box::new(|icon| icon.opacity(0.))),
            Delay::Icon(name, color) => {
                let color = color.icon_color(cx);
                Some(Box::new(move |icon| {
                    icon.path(name.path()).text_color(color)
                }))
            }
        };
        let spinner_icon = match waiting {
            Some(waiting) => icon
                .with_animations(
                    "spinner-rotate-delayed",
                    vec![
                        Animation::new(LOADING_DELAY).with_max_fps(DELAY_CHECKS_PER_SECOND),
                        Animation::new(ROTATION).repeat(),
                    ],
                    move |icon, phase, delta| match phase {
                        0 => waiting(icon),
                        _ => rotate(icon, delta),
                    },
                )
                .into_any_element(),
            None => icon
                .with_animation("spinner-rotate", Animation::new(ROTATION).repeat(), rotate)
                .into_any_element(),
        };

        let mut el = div().h_flex().gap(gap).items_center().child(spinner_icon);

        if let Some(label_text) = self.label {
            el = el.child(Label::new(label_text).size(label_size).color(Color::Muted));
        }

        el
    }
}
