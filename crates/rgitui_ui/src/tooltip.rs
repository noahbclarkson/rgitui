use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    div, rems, AnyView, App, Context, Empty, Font, Global, MouseDownEvent, Pixels, SharedString,
    TextRun, Window,
};
use rgitui_theme::{Color, MotionDuration, StyledExt, UiFont};

use crate::{KeyBinding, Label, LabelSize, MotionExt};

/// How long the pointer rests on a control before its tooltip shows: gpui's
/// own delay, which nothing here changes.
const SHOW_DELAY: Duration = Duration::from_millis(500);

/// When a mouse button last went down in any window.
struct LastPress(Instant);

impl Global for LastPress {}

/// Notes every press inside `root`, the outermost element of a window, for the
/// tooltips in it: gpui does not call off a tooltip that is waiting to show
/// when the control is pressed, so it would come up over whatever the press
/// opened.
pub fn track_presses<E: InteractiveElement>(root: E) -> E {
    root.capture_any_mouse_down(|_: &MouseDownEvent, _, cx| {
        let now = cx.background_executor().now();
        cx.set_global(LastPress(now));
    })
}

/// Whether a tooltip due at `now` was overtaken by a press while it waited.
fn overtaken_by_press(pressed: Option<Instant>, now: Instant) -> bool {
    pressed.is_some_and(|pressed| now.duration_since(pressed) < SHOW_DELAY)
}

/// Factory for creating tooltip closures suitable for GPUI's `.tooltip()` API.
pub struct Tooltip;

impl Tooltip {
    /// Create a tooltip closure suitable for GPUI's `.tooltip()` method.
    /// Returns a closure that constructs a `TooltipView` as an `AnyView`.
    pub fn text(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
        Self::build(text.into(), None, None)
    }

    /// Create a tooltip with a keyboard shortcut hint, shown muted at the end
    /// of the title line.
    pub fn with_shortcut(
        text: impl Into<SharedString>,
        shortcut: impl Into<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView {
        Self::build(text.into(), Some(shortcut.into()), None)
    }

    /// Create a tooltip with a second, muted line of detail under the title:
    /// a full path behind a truncated name, or why a control is disabled.
    pub fn with_meta(
        text: impl Into<SharedString>,
        meta: impl Into<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView {
        Self::build(text.into(), None, Some(meta.into()))
    }

    /// A tooltip with both a shortcut on the title line and a muted detail
    /// line under it. Either may be `None`.
    pub fn with_shortcut_and_meta(
        text: impl Into<SharedString>,
        shortcut: Option<SharedString>,
        meta: Option<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView {
        Self::build(text.into(), shortcut, meta)
    }

    fn build(
        text: SharedString,
        shortcut: Option<SharedString>,
        meta: Option<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView {
        move |_window: &mut Window, cx: &mut App| {
            let pressed = cx.try_global::<LastPress>().map(|press| press.0);
            if overtaken_by_press(pressed, cx.background_executor().now()) {
                return cx.new(|_| Empty).into();
            }
            let text = text.clone();
            let shortcut = shortcut.clone();
            let meta = meta.clone();
            cx.new(move |_cx: &mut Context<TooltipView>| TooltipView {
                text,
                shortcut,
                meta,
            })
            .into()
        }
    }
}

/// Widest a tooltip's card grows, in rems, before its text wraps.
const MAX_WIDTH_REMS: f32 = 20.;
/// The card's padding either side of its text, in rems (`px_2`).
const PADDING_REMS: f32 = 0.5;
/// The sizes the title and the detail line are drawn at, in rems: what
/// `LabelSize::Small` and `LabelSize::XSmall` set.
const TITLE_REMS: f32 = 0.875;
const META_REMS: f32 = 0.75;

/// The width the card is fixed at, or `None` to let it be as wide as its text.
///
/// gpui lays a tooltip out at its smallest size, and text measured that way
/// has no width to wrap to: it comes out on one line however long it is, and
/// a maximum width on the card only cuts the card short while the text runs
/// on past it, off the window if the control is near the edge. Text that would
/// not fit therefore gets a card of a definite width, which it wraps inside.
fn fixed_card_width(text_widths: &[Pixels], padding: Pixels, max_width: Pixels) -> Option<Pixels> {
    text_widths
        .iter()
        .any(|width| *width + padding * 2. > max_width)
        .then_some(max_width)
}

/// How wide `text` is drawn in `font` at `font_size`, on one line.
fn text_width(text: &SharedString, font: &Font, font_size: Pixels, window: &Window) -> Pixels {
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text.clone(), font_size, &[run], None)
        .width
}

/// A tooltip view for use with GPUI's `.tooltip()` API.
pub struct TooltipView {
    text: SharedString,
    shortcut: Option<SharedString>,
    meta: Option<SharedString>,
}

impl Render for TooltipView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if crate::context_menu::a_menu_is_open(cx) {
            return div().into_any_element();
        }
        let rem_size = window.rem_size();
        let font = cx
            .try_global::<UiFont>()
            .map(|font| font.0.clone())
            .unwrap_or_else(|| window.text_style().font());
        // Only text that has no line breaks of its own is measured: one with
        // them wraps at them already.
        let mut widths = Vec::with_capacity(2);
        if self.shortcut.is_none() && !self.text.contains('\n') {
            widths.push(text_width(&self.text, &font, rem_size * TITLE_REMS, window));
        }
        if let Some(meta) = self.meta.as_ref().filter(|meta| !meta.contains('\n')) {
            widths.push(text_width(meta, &font, rem_size * META_REMS, window));
        }
        let card_width =
            fixed_card_width(&widths, rem_size * PADDING_REMS, rem_size * MAX_WIDTH_REMS);

        let title = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            // Free to shrink below its text, so a card of fixed width wraps
            // the title instead of the row pushing past it.
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(self.text.clone())
                        .size(LabelSize::Small)
                        .color(Color::Default),
                ),
            )
            .when_some(self.shortcut.clone(), |row, shortcut| {
                row.child(KeyBinding::new(shortcut))
            });

        // gpui places a tooltip one pixel from the pointer, so the card would
        // sit under the cursor graphic; the transparent padding moves it clear.
        // It fades in rather than popping: after the hover delay the eye is
        // on the control, and a short fade says the card belongs to it.
        div()
            .when_some(cx.try_global::<UiFont>(), |root, font| {
                root.font(font.0.clone())
            })
            .pl_2()
            .pt_2p5()
            .child(
                div()
                    .v_flex()
                    .map(|card| match card_width {
                        Some(width) => card.w(width),
                        None => card.max_w(rems(MAX_WIDTH_REMS)),
                    })
                    .px_2()
                    .py_1()
                    .gap_0p5()
                    .elevation_2(cx)
                    .child(title)
                    .when_some(self.meta.clone(), |card, meta| {
                        card.child(Label::new(meta).size(LabelSize::XSmall).color(Color::Muted))
                    })
                    .fade_in("tooltip-entrance", MotionDuration::Fast),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{fixed_card_width, overtaken_by_press, SHOW_DELAY};
    use gpui::px;
    use std::time::{Duration, Instant};

    #[test]
    fn a_press_while_a_tooltip_waits_calls_it_off() {
        let pressed = Instant::now();
        assert!(overtaken_by_press(Some(pressed), pressed));
        assert!(overtaken_by_press(
            Some(pressed),
            pressed + Duration::from_millis(400)
        ));
        assert!(!overtaken_by_press(Some(pressed), pressed + SHOW_DELAY));
        assert!(!overtaken_by_press(None, pressed));
    }

    #[test]
    fn a_short_tooltip_is_as_wide_as_its_text() {
        assert_eq!(fixed_card_width(&[px(120.)], px(8.), px(320.)), None);
        assert_eq!(fixed_card_width(&[], px(8.), px(320.)), None);
    }

    #[test]
    fn a_long_title_or_detail_line_fixes_the_card_at_its_widest() {
        assert_eq!(
            fixed_card_width(&[px(470.)], px(8.), px(320.)),
            Some(px(320.))
        );
        assert_eq!(
            fixed_card_width(&[px(100.), px(310.)], px(8.), px(320.)),
            Some(px(320.))
        );
    }
}
