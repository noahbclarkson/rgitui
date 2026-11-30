//! What every workspace dialog is drawn with.
//!
//! Each dialog used to build its own backdrop and card, and they drifted: four
//! widths, two paddings, three backdrop strengths, hint text above the buttons
//! in some and beside them in none. The create-stash dialog went further and
//! attached its contents to the backdrop instead of the card, so it drew as a
//! row of loose pieces across the window and its field sat outside the element
//! that handles Escape, which left the dialog impossible to close from the
//! keyboard. [`Dialog`] owns that structure on top of [`rgitui_ui::Modal`], so
//! a dialog only says what goes in it: title, body rows, footer hint and
//! buttons.
//!
//! The card is capped to the window height and its body scrolls, so a dialog
//! stays usable in a small window. A press on the backdrop dismisses; it is a
//! press rather than a click so that selecting text in a field and releasing
//! outside the card does not close the dialog under the user.

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, App, Context, Div, FocusHandle, Hsla, KeyDownEvent, SharedString, Window,
};
use rgitui_theme::{Color, StyledExt};
use rgitui_ui::{Icon, IconName, IconSize, Label, LabelSize, Modal};
use smallvec::SmallVec;

use crate::keymap;
use crate::CommandId;

/// Width of a dialog that asks for a name or a confirmation.
pub(crate) const DIALOG_WIDTH: f32 = 440.;
/// Width of a dialog with several fields or long values, such as a URL.
pub(crate) const DIALOG_WIDTH_WIDE: f32 = 520.;

/// A dialog's contents, laid out by [`Dialog::render`].
pub(crate) struct Dialog {
    id: &'static str,
    width: f32,
    icon: Option<IconName>,
    title: SharedString,
    body: SmallVec<[AnyElement; 4]>,
    hint: Option<SharedString>,
    buttons: SmallVec<[AnyElement; 2]>,
    tab_order: Vec<FocusHandle>,
}

impl Dialog {
    /// A dialog titled `title`. `id` must be unique among open dialogs.
    pub(crate) fn new(id: &'static str, title: impl Into<SharedString>) -> Self {
        Self {
            id,
            width: DIALOG_WIDTH,
            icon: None,
            title: title.into(),
            body: SmallVec::new(),
            hint: None,
            buttons: SmallVec::new(),
            tab_order: Vec::new(),
        }
    }

    /// A small muted icon before the title, naming the kind of thing the
    /// dialog acts on.
    pub(crate) fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub(crate) fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// A row of the body, in order.
    pub(crate) fn child(mut self, child: impl IntoElement) -> Self {
        self.body.push(child.into_any_element());
        self
    }

    /// The keyboard hint shown at the left of the footer.
    pub(crate) fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// A footer button. Add the secondary action first and the primary last, so
    /// the primary sits at the right edge as in every other dialog.
    pub(crate) fn button(mut self, button: impl IntoElement) -> Self {
        self.buttons.push(button.into_any_element());
        self
    }

    /// The fields in the order Tab visits them, when that differs from their
    /// order on screen. Tab always goes on through the footer buttons and
    /// wraps within the dialog; without this it follows the screen order.
    pub(crate) fn tab_order(mut self, fields: Vec<FocusHandle>) -> Self {
        self.tab_order = fields;
        self
    }

    /// Draws the dialog over the window.
    ///
    /// `focus_handle` is tracked by an element around the modal that carries
    /// `key_context` and the handlers of the `commands!` blocks in `views`, so
    /// `Escape` and the list commands reach `dispatch` whether the dialog
    /// itself or one of its fields has focus. A press on the backdrop calls
    /// `on_dismiss`.
    pub(crate) fn render<V: 'static>(
        self,
        focus_handle: &FocusHandle,
        key_context: &'static str,
        views: &[&'static str],
        dispatch: fn(&mut V, CommandId, &mut Window, &mut Context<V>),
        on_dismiss: fn(&mut V, &mut Context<V>),
        cx: &mut Context<V>,
    ) -> AnyElement {
        let view = cx.weak_entity();
        let tab_order = self.tab_order;
        let dialog_focus = focus_handle.clone();

        let mut modal = Modal::new()
            .id(SharedString::from(format!("{}-backdrop", self.id)))
            .title(self.title)
            .width(self.width)
            .on_dismiss(move |_, cx| {
                view.update(cx, on_dismiss).ok();
            })
            .footer(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .children(self.buttons),
            )
            // Tab and Shift+Tab walk every field and button in the dialog and
            // wrap inside it, so the dialog can be completed from the keyboard
            // and focus never escapes to the window behind it.
            .map_card(move |card| {
                card.on_key_down(move |event: &KeyDownEvent, window, cx| {
                    let keystroke = &event.keystroke;
                    let modifiers = keystroke.modifiers;
                    if keystroke.key != "tab"
                        || modifiers.control
                        || modifiers.alt
                        || modifiers.platform
                    {
                        return;
                    }
                    let reverse = modifiers.shift;
                    let focused = tab_order.iter().position(|field| field.is_focused(window));
                    match next_field(focused, tab_order.len(), reverse) {
                        Some(next) => tab_order[next].focus(window, cx),
                        None => step_focus_within(&dialog_focus, reverse, window, cx),
                    }
                    cx.stop_propagation();
                })
            });
        if let Some(icon) = self.icon {
            modal = modal.icon(icon);
        }
        if let Some(hint) = self.hint {
            modal = modal.footer_start(
                Label::new(hint)
                    .size(LabelSize::XSmall)
                    .color(Color::Placeholder)
                    .truncate(),
            );
        }
        for child in self.body {
            modal = modal.child(child);
        }

        // The focus and the key handlers sit on an element around the modal
        // rather than on its card, so they reach every field inside it and
        // need no access to this view from inside the modal's render.
        div()
            .id(SharedString::from(self.id))
            .track_focus(focus_handle)
            .map(|el| keymap::bind_actions(el, key_context, views, cx, dispatch))
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(modal)
            .into_any_element()
    }
}

/// The listed field Tab moves to from the listed field `focused`, or `None`
/// when Tab should step on through the dialog's tab stops instead: past the
/// last listed field (onto the buttons), before the first, or from anything
/// that is not a listed field.
fn next_field(focused: Option<usize>, count: usize, reverse: bool) -> Option<usize> {
    let index = focused?;
    if reverse {
        index.checked_sub(1)
    } else {
        Some(index + 1).filter(|&next| next < count)
    }
}

/// The most tab stops a window is expected to hold; bounds the walk below.
const MAX_TAB_STOPS: usize = 512;

/// Moves focus to the next (or previous) tab stop inside `container`,
/// wrapping within it. gpui's tab order spans the whole window, so this steps
/// through it until focus lands inside the container again; if the container
/// has no tab stop at all, focus goes back where it was.
pub(crate) fn step_focus_within(
    container: &FocusHandle,
    reverse: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let start = window.focused(cx);
    for _ in 0..MAX_TAB_STOPS {
        if reverse {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        if container.contains_focused(window, cx) {
            return;
        }
    }
    if let Some(start) = start {
        window.focus(&start, cx);
    }
}

/// The dimming behind an overlay that is not a [`Dialog`] (the palette, the
/// shortcuts sheet, the theme editor): the theme's own background, half
/// opaque, matching [`Modal`], so it reads as "behind" in light and dark
/// themes alike.
pub(crate) fn backdrop(background: Hsla) -> Hsla {
    Hsla {
        a: 0.5,
        ..background
    }
}

/// A labelled field: the label above, the control below.
pub(crate) fn field(label: impl Into<SharedString>, control: impl IntoElement) -> Div {
    div()
        .v_flex()
        .gap_1p5()
        .child(
            Label::new(label.into())
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .child(control)
}

/// The line under a field: the problem with what was typed when there is one,
/// otherwise the hint, if any.
///
/// The line keeps its height when empty, so a message appearing or clearing as
/// the user types never moves the buttons under the pointer.
pub(crate) fn field_note(
    hint: Option<SharedString>,
    error: Option<SharedString>,
) -> impl IntoElement {
    let row = div()
        .flex()
        .flex_row()
        .items_start()
        .gap_1p5()
        .min_h(px(18.));
    match (error, hint) {
        (Some(error), _) => row
            .child(
                div().pt_0p5().child(
                    Icon::new(IconName::XCircle)
                        .size(IconSize::XSmall)
                        .color(Color::Error),
                ),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(error)
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                ),
            ),
        (None, Some(hint)) => row.child(
            div()
                .flex_1()
                .min_w_0()
                .child(Label::new(hint).size(LabelSize::XSmall).color(Color::Muted)),
        ),
        (None, None) => row,
    }
}

/// A read-only fact about what the dialog acts on, such as the commit a tag
/// will point at: a muted label, then the value with its icon.
pub(crate) fn context_line(
    label: impl Into<SharedString>,
    icon: IconName,
    value: impl Into<SharedString>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .min_w_0()
        .child(
            Label::new(label.into())
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Label::new(value.into()).size(LabelSize::Small).truncate()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_follows_the_listed_fields_then_steps_on_to_the_buttons() {
        assert_eq!(next_field(Some(0), 3, false), Some(1));
        assert_eq!(next_field(Some(2), 3, false), None, "past the last field");
        assert_eq!(next_field(Some(1), 3, true), Some(0));
        assert_eq!(next_field(Some(0), 3, true), None, "before the first field");
        assert_eq!(next_field(None, 3, false), None, "from a button");
        assert_eq!(next_field(None, 0, true), None);
    }

    #[test]
    fn the_backdrop_keeps_the_theme_hue_at_half_opacity() {
        let background = Hsla {
            h: 0.6,
            s: 0.2,
            l: 0.1,
            a: 1.0,
        };
        let dimmed = backdrop(background);
        assert_eq!(dimmed.a, 0.5);
        assert_eq!((dimmed.h, dimmed.s, dimmed.l), (0.6, 0.2, 0.1));
    }
}
