use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, px, App, ClickEvent, CursorStyle, ElementId, FocusHandle, KeyDownEvent, SharedString,
    Window,
};
use rgitui_theme::{rems_from_px, ActiveTheme, Radius};

use crate::{Icon, IconName, IconSize, Label, LabelSize};

/// A checkbox with checked/unchecked/indeterminate states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    Unchecked,
    Checked,
    Indeterminate,
}

/// Event-agnostic toggle callback shared between pointer and keyboard activation.
type ToggleHandler = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct Checkbox {
    id: ElementId,
    state: CheckState,
    disabled: bool,
    label: Option<SharedString>,
    focus_handle: Option<FocusHandle>,
    on_click: Option<crate::ClickHandler>,
    on_toggle: Option<ToggleHandler>,
}

impl Checkbox {
    pub fn new(id: impl Into<ElementId>, state: CheckState) -> Self {
        Self {
            id: id.into(),
            state,
            disabled: false,
            label: None,
            focus_handle: None,
            on_click: None,
            on_toggle: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Render an accessible label beside the box. The full row becomes the
    /// clickable hit target with padding to exceed the minimum touch size.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Provide a focus handle so the checkbox can receive keyboard focus and
    /// toggle on Space/Enter. The handle is owned by the parent view; supply it
    /// via `cx.focus_handle()` and pair it with [`Checkbox::on_toggle`].
    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// Set an event-agnostic toggle handler invoked by both pointer clicks on
    /// the labeled row and keyboard activation (Space/Enter) while focused.
    pub fn on_toggle(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Checkbox {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();

        let (bg, border, icon) = match self.state {
            CheckState::Checked => (
                colors.text_accent,
                colors.text_accent,
                Some(IconName::Check),
            ),
            CheckState::Indeterminate => (
                colors.text_accent,
                colors.text_accent,
                Some(IconName::Minus),
            ),
            CheckState::Unchecked => (colors.element_background, colors.border, None),
        };

        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        let focus_color = colors.border_focused;

        let mut box_el = div()
            .flex()
            .items_center()
            .justify_center()
            // Whole even in a row short of space: a squeezed box no longer
            // shows whether it is checked.
            .flex_none()
            .size(rems_from_px(16.))
            .rounded(Radius::SMALL)
            .bg(bg)
            .border_1()
            .border_color(border);

        if let Some(icon_name) = icon {
            box_el = box_el.child(Icon::new(icon_name).size(IconSize::XSmall).color(
                rgitui_theme::Color::Custom(colors.elevated_surface_background),
            ));
        }

        // Labeled variant: the whole row is the hit target, padded to exceed the
        // ~24px accessible minimum, and keyboard-toggleable when focused.
        if let Some(label) = self.label {
            let mut row = div()
                .id(self.id)
                .flex()
                .items_center()
                .gap_2()
                .px(px(6.))
                .py(px(4.))
                // The padding is for the pointer; the box itself lines up with
                // the fields above it.
                .ml(px(-7.))
                .rounded(Radius::MEDIUM)
                // Transparent until keyboard focus arrives, so the focus ring
                // does not move the row.
                .border_1()
                .border_color(gpui::transparent_black())
                .child(box_el)
                .child(
                    div()
                        .min_w_0()
                        .child(Label::new(label).size(LabelSize::Small)),
                );

            if self.disabled {
                row = row.opacity(0.5);
            } else {
                row = row
                    .cursor(CursorStyle::PointingHand)
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg));

                let on_toggle = self.on_toggle;

                if let Some(handle) = self.focus_handle {
                    row = row
                        .track_focus(&handle)
                        .focus_visible(move |s| s.border_color(focus_color));
                    if let Some(toggle) = on_toggle.clone() {
                        row = row.on_key_down(move |event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "space" | "enter") {
                                toggle(window, cx);
                            }
                        });
                    }
                }

                if let Some(toggle) = on_toggle {
                    row = row.on_click(move |_event, window, cx| toggle(window, cx));
                } else if let Some(on_click) = self.on_click {
                    row = row.on_click(on_click);
                }
            }

            return row.into_any_element();
        }

        // Bare variant: the box alone, for a row that brings its own label.
        let mut container = box_el.id(self.id);

        if self.disabled {
            container = container.opacity(0.5);
        } else {
            // Hover must never repaint the box's fill: a checked box under the
            // pointer would read as unchecked right after the click that
            // checked it. A filled box dims slightly; an empty one firms up
            // its border.
            container = container.cursor(CursorStyle::PointingHand);
            container = if self.state == CheckState::Unchecked {
                let hover_border = colors.text_muted;
                container
                    .hover(move |s| s.border_color(hover_border))
                    .active(move |s| s.bg(active_bg))
            } else {
                container
                    .hover(|s| s.opacity(0.85))
                    .active(|s| s.opacity(0.7))
            };

            // A box that does something is a tab stop with a visible focus
            // ring, and gpui clicks a focused element on Enter or Space, so it
            // works from the keyboard as well as the pointer. The ring is a
            // spread shadow: no layout shift, and it shows on a checked box
            // whose border already has the accent colour.
            let has_action = self.on_click.is_some() || self.on_toggle.is_some();
            if has_action {
                container = container.tab_index(0).focus_visible(move |s| {
                    s.shadow(vec![gpui::BoxShadow {
                        color: focus_color,
                        offset: gpui::point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(2.),
                        inset: false,
                    }])
                });
            }
            if let Some(toggle) = self.on_toggle {
                container = container.on_click(move |_event, window, cx| toggle(window, cx));
            } else if let Some(on_click) = self.on_click {
                container = container.on_click(on_click);
            }
        }

        container.into_any_element()
    }
}
