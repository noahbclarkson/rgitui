use gpui::prelude::*;
use gpui::{
    div, px, radians, svg, AnimationExt, AnyElement, App, ElementId, MouseButton, SharedString,
    StyleRefinement, Transformation, Window,
};
use rgitui_theme::motion::{self, lerp};
use rgitui_theme::{ActiveTheme, Color, MotionDuration, MotionEasing, StyledExt};

use crate::{ClickHandler, IconName, IconSize, Label, LabelSize};

/// How far a disclosure chevron is turned, in radians, at eased progress
/// `delta` of a change to `open`: a right-pointing chevron turned a quarter
/// turn clockwise points down.
fn chevron_angle(open: bool, delta: f32) -> f32 {
    let quarter_turn = std::f32::consts::FRAC_PI_2;
    let (from, to) = if open {
        (0.0, quarter_turn)
    } else {
        (quarter_turn, 0.0)
    };
    lerp(from, to, delta)
}

/// A disclosure chevron: pointing right when closed, down when open.
///
/// With `animate`, the chevron turns between the two over
/// [`MotionDuration::Fast`], which shows that the click toggled the section.
/// Pass `animate` only for the one disclosure the user just toggled, never for
/// every row of a list: the turn runs when the chevron first renders in its
/// new state, so a chevron mounting already open (a list scrolling, a panel
/// opening) would otherwise turn for no reason.
pub fn disclosure_chevron(
    id: impl Into<ElementId>,
    open: bool,
    animate: bool,
    size: IconSize,
    color: Color,
    cx: &App,
) -> AnyElement {
    let size = size.rems();
    let chevron = svg()
        .path(IconName::ChevronRight.path())
        .text_color(color.icon_color(cx))
        .size(size)
        .flex_shrink_0()
        .min_w(size)
        .min_h(size);
    if animate {
        let id: ElementId = id.into();
        chevron
            .with_animation(
                (id, if open { "open" } else { "closed" }),
                motion::animation(MotionDuration::Fast, MotionEasing::Move),
                move |chevron, delta| {
                    chevron.with_transformation(Transformation::rotate(radians(chevron_angle(
                        open, delta,
                    ))))
                },
            )
            .into_any_element()
    } else {
        chevron
            .with_transformation(Transformation::rotate(radians(chevron_angle(open, 1.0))))
            .into_any_element()
    }
}

/// A reusable disclosure (collapsible section header) component.
///
/// Shows a chevron icon indicating expanded/collapsed state, a label,
/// and triggers a callback when clicked. The parent manages the open/closed state.
///
/// The header is a tab stop: it can be focused with the keyboard and toggled
/// with Enter or Space, and shows a focus ring when reached via the keyboard.
#[derive(IntoElement)]
pub struct Disclosure {
    id: ElementId,
    is_open: bool,
    animate: bool,
    label: SharedString,
    tab_index: isize,
    on_toggle: Option<ClickHandler>,
}

impl Disclosure {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>, is_open: bool) -> Self {
        Self {
            id: id.into(),
            is_open,
            animate: false,
            label: label.into(),
            tab_index: 0,
            on_toggle: None,
        }
    }

    /// Turns the chevron to its new state instead of snapping to it. Set it
    /// for the disclosure the user just toggled; see [`disclosure_chevron`].
    pub fn animate(mut self, animate: bool) -> Self {
        self.animate = animate;
        self
    }

    /// Sets the keyboard tab order for the header. Defaults to `0`.
    pub fn tab_index(mut self, tab_index: isize) -> Self {
        self.tab_index = tab_index;
        self
    }

    pub fn on_toggle(
        mut self,
        handler: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Disclosure {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        let focus_color = colors.border_focused;

        let chevron = disclosure_chevron(
            self.id.clone(),
            self.is_open,
            self.animate,
            IconSize::XSmall,
            Color::Muted,
            cx,
        );

        let mut row = div()
            .id(self.id)
            .h_flex()
            .gap(px(4.))
            .items_center()
            .cursor_pointer()
            .tab_index(self.tab_index)
            .rounded_small()
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
            .focus_visible(move |s: StyleRefinement| s.border_color(focus_color))
            .child(chevron)
            .child(
                Label::new(self.label)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );

        if let Some(handler) = self.on_toggle {
            // GPUI dispatches `on_click` for Enter/Space while the element is focused,
            // so this also serves as the keyboard toggle.
            row = row
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |event, window, cx| handler(event, window, cx));
        }

        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chevron_turns_a_quarter_turn_each_way() {
        let quarter = std::f32::consts::FRAC_PI_2;
        assert_eq!(
            chevron_angle(true, 0.0),
            0.0,
            "opening starts pointing right"
        );
        assert_eq!(chevron_angle(true, 1.0), quarter, "and ends pointing down");
        assert_eq!(chevron_angle(false, 0.0), quarter);
        assert_eq!(chevron_angle(false, 1.0), 0.0);
        assert_eq!(chevron_angle(true, 0.5), quarter / 2.0);
    }
}
