//! The buttons a list row shows while the pointer is on it.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, Hsla, SharedString};
use rgitui_theme::StyledExt;

/// `actions` over the right end of a row, while a pointer hovers `group`, which
/// the row must be, as well as `relative()`.
///
/// They take no width, so a name keeps the whole row until the user reaches for
/// an action, and they are not painted while hidden, so they cannot be clicked
/// by accident. `background` is what the list is drawn on and `tint` the row's
/// own fill, which may be translucent; together they cover the text below.
pub(crate) fn row_actions(
    group: impl Into<SharedString>,
    background: Hsla,
    tint: Hsla,
    actions: impl IntoIterator<Item = AnyElement>,
) -> gpui::Div {
    div()
        .absolute()
        .top_0()
        .right_0()
        .h_full()
        .invisible()
        .group_hover(group, |s| s.visible())
        .bg(background)
        .child(
            div()
                .h_full()
                .h_flex()
                .pl(px(6.))
                .pr(px(4.))
                .gap(px(2.))
                .bg(tint)
                .children(actions),
        )
}

/// The gap before an action that throws something away, so that a near-miss on
/// its neighbour does not land on it.
pub(crate) fn before_destructive() -> AnyElement {
    div().w(px(6.)).flex_shrink_0().into_any_element()
}
