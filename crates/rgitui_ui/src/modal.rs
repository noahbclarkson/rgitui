use gpui::prelude::*;
use gpui::{
    div, px, relative, Animation, AnimationExt, AnyElement, App, Div, ElementId, Hsla, MouseButton,
    SharedString, Stateful, Window,
};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use smallvec::SmallVec;
use std::rc::Rc;
use std::time::Duration;

use crate::{ButtonSize, Icon, IconButton, IconName, IconSize, Label, LabelSize};

type DismissHandler = Rc<dyn Fn(&mut Window, &mut App) + 'static>;
type CardMapper = Box<dyn FnOnce(Stateful<Div>) -> Stateful<Div> + 'static>;

/// A dialog layout: a dimmed backdrop centring a card with a header, a
/// scrolling body and an optional footer.
///
/// `Modal` is stateless. It draws the layout, the entrance motion and the
/// backdrop, and reports a click on the backdrop through
/// [`Modal::on_dismiss`]. Focus, the key context and Enter/Escape handling
/// belong to the view that owns the dialog: attach them to the card with
/// [`Modal::map_card`] (`track_focus`, `key_context`, `on_action`).
///
/// Anatomy follows Zed's modal: header (optional icon, title, optional muted
/// description, optional close button), body sections, and a footer split
/// into a start slot (a hint or secondary link) and an end slot (buttons,
/// Cancel first and the primary action last).
#[derive(IntoElement)]
pub struct Modal {
    id: ElementId,
    icon: Option<IconName>,
    title: Option<SharedString>,
    description: Option<SharedString>,
    body: SmallVec<[AnyElement; 2]>,
    footer_start: Option<AnyElement>,
    footer: Option<AnyElement>,
    width: f32,
    dismiss_button: bool,
    on_dismiss: Option<DismissHandler>,
    map_card: Option<CardMapper>,
}

impl Default for Modal {
    fn default() -> Self {
        Self::new()
    }
}

impl Modal {
    pub fn new() -> Self {
        Self {
            id: "modal".into(),
            icon: None,
            title: None,
            description: None,
            body: SmallVec::new(),
            footer_start: None,
            footer: None,
            width: 480.0,
            dismiss_button: false,
            on_dismiss: None,
            map_card: None,
        }
    }

    /// Element id of the backdrop. Give each modal that can coexist with
    /// another its own id so their element state does not collide.
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = id.into();
        self
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// A small muted icon before the title.
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// One muted line under the title saying what the dialog will do.
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.body.push(child.into_any_element());
        self
    }

    /// The footer's end slot, right-aligned: the dialog's buttons, Cancel
    /// first and the primary action last.
    pub fn footer(mut self, footer: impl IntoElement) -> Self {
        self.footer = Some(footer.into_any_element());
        self
    }

    /// The footer's start slot, left-aligned: a hint or a secondary link.
    pub fn footer_start(mut self, footer_start: impl IntoElement) -> Self {
        self.footer_start = Some(footer_start.into_any_element());
        self
    }

    /// Show a close button in the header. It calls the
    /// [`Modal::on_dismiss`] handler, so set one.
    pub fn dismiss_button(mut self, show: bool) -> Self {
        self.dismiss_button = show;
        self
    }

    /// Called when the user presses the mouse on the backdrop outside the
    /// card, or clicks the header's close button.
    pub fn on_dismiss(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_dismiss = Some(Rc::new(handler));
        self
    }

    /// Adjust the card element: attach `track_focus`, a `key_context` and
    /// action handlers so the owning view can drive the dialog by keyboard.
    pub fn map_card(mut self, map: impl FnOnce(Stateful<Div>) -> Stateful<Div> + 'static) -> Self {
        self.map_card = Some(Box::new(map));
        self
    }
}

impl RenderOnce for Modal {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let backdrop_color = Hsla {
            a: 0.5,
            ..colors.background
        };

        // The card occludes the backdrop, so a press inside the card never
        // reaches the backdrop's dismiss handler.
        let mut card = div()
            .id("modal-card")
            .occlude()
            .v_flex()
            .w(px(self.width))
            // Never taller or wider than the window: the body scrolls instead,
            // so a dialog stays usable in a small window.
            .max_h(relative(0.85))
            .max_w(relative(0.95))
            .elevation_3(cx)
            .overflow_hidden();

        let close = if self.dismiss_button {
            self.on_dismiss.clone().map(|on_dismiss| {
                IconButton::new("modal-dismiss", IconName::X)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .on_click(move |_, window, cx| on_dismiss(window, cx))
            })
        } else {
            None
        };

        if self.title.is_some() || self.icon.is_some() || close.is_some() {
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_start()
                    .gap_2()
                    .px_4()
                    .pt_3()
                    .pb_1()
                    .when_some(self.icon, |row, icon| {
                        // Nudge the icon onto the title's first line.
                        row.child(
                            div()
                                .pt_0p5()
                                .child(Icon::new(icon).size(IconSize::Medium).color(Color::Muted)),
                        )
                    })
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .when_some(self.title, |col, title| {
                                col.child(
                                    Label::new(title)
                                        .size(LabelSize::Default)
                                        .weight(gpui::FontWeight::MEDIUM),
                                )
                            })
                            .when_some(self.description, |col, description| {
                                col.child(
                                    Label::new(description)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                            }),
                    )
                    .children(close),
            );
        }

        let mut body = div()
            .id("modal-body")
            .v_flex()
            .min_h_0()
            .px_4()
            .py_3()
            .gap_3()
            .overflow_y_scroll();
        for child in self.body {
            body = body.child(child);
        }
        card = card.child(body);

        if self.footer.is_some() || self.footer_start.is_some() {
            card = card.child(
                div()
                    .h_flex()
                    .flex_none()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .child(
                        div()
                            .h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .children(self.footer_start),
                    )
                    .when_some(self.footer, |row, footer| {
                        row.child(div().h_flex().flex_none().gap_2().child(footer))
                    }),
            );
        }

        if let Some(map) = self.map_card {
            card = map(card);
        }

        // Fade in and settle 6px: short enough not to delay typing, and the
        // motion says where the dialog came from. No exit animation, so a
        // dismissed dialog never lingers over the content it covered.
        let card = card.with_animation(
            "modal-entrance",
            Animation::new(Duration::from_millis(150)).with_easing(gpui::ease_out_quint()),
            |card, delta| card.opacity(delta).mt(px(6. * (1. - delta))),
        );

        div()
            .id(self.id)
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(backdrop_color)
            .when_some(self.on_dismiss, |backdrop, on_dismiss| {
                backdrop.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    on_dismiss(window, cx)
                })
            })
            .child(card)
    }
}
