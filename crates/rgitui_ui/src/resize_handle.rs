use gpui::prelude::*;
use gpui::{div, px, Axis, Div, ElementId, Hsla, SharedString, Stateful};

/// Thickness of the line a resize handle lights while it is hovered or
/// dragged.
const LIT_THICKNESS: f32 = 2.0;
/// Thickness of the divider a handle draws at rest, when it draws one.
const REST_THICKNESS: f32 = 1.0;

/// A strip to drag a split by, with one line down its middle: the divider
/// itself at rest when `rest` gives it a colour, nothing otherwise, and a
/// thicker line in `lit` while the pointer is over the strip, which stays lit
/// while it is dragged.
///
/// `axis` is the direction the split moves: [`Axis::Horizontal`] for a handle
/// that changes a width (a vertical strip with a column-resize cursor),
/// [`Axis::Vertical`] for one that changes a height. `thickness` is the
/// strip's hit area across that axis. The caller places the strip and attaches
/// the drag: absolutely, straddling a border something else draws (`rest`
/// `None`), or in the flow as the divider between two panes (`rest` its
/// colour).
///
/// Only the line is ever lit, never the strip. Filling the whole strip drew a
/// band as wide as the hit area with the pane's own border showing through
/// it, which read as two lines.
pub fn resize_handle(
    id: impl Into<SharedString>,
    axis: Axis,
    thickness: f32,
    rest: Option<Hsla>,
    lit: Hsla,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let line = div()
        .id(ElementId::Name(format!("{id}-line").into()))
        .flex_shrink_0()
        .when_some(rest, |line, rest| line.bg(rest));
    let line = match axis {
        Axis::Horizontal => line
            .h_full()
            .w(px(REST_THICKNESS))
            .group_hover(id.clone(), move |s| {
                s.w(px(LIT_THICKNESS)).bg(lit.opacity(0.6))
            })
            .group_active(id.clone(), move |s| s.w(px(LIT_THICKNESS)).bg(lit)),
        Axis::Vertical => line
            .w_full()
            .h(px(REST_THICKNESS))
            .group_hover(id.clone(), move |s| {
                s.h(px(LIT_THICKNESS)).bg(lit.opacity(0.6))
            })
            .group_active(id.clone(), move |s| s.h(px(LIT_THICKNESS)).bg(lit)),
    };
    let strip = div()
        .id(ElementId::Name(id.clone()))
        .group(id)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center();
    match axis {
        Axis::Horizontal => strip
            .w(px(thickness))
            .h_full()
            .flex_row()
            .cursor_col_resize()
            .child(line),
        Axis::Vertical => strip
            .h(px(thickness))
            .w_full()
            .flex_col()
            .cursor_row_resize()
            .child(line),
    }
}
