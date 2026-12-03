//! Heights of list rows that hold code.
//!
//! A row of UI text grows with the UI font size ([`rgitui_theme::scaled_px`]);
//! a row that also shows code (a hash, a line of a file, a search match)
//! must grow with the code font size too, or a large code font clips. These
//! rows live in `uniform_list`s, so the height is computed once per render
//! and given to every row rather than left to the content.

use gpui::{px, Pixels};
use rgitui_theme::scaled_px;

/// The height of a row designed as `base` pixels at the default sizes, grown
/// by whichever has grown more: the UI font (through `rem_size`, the window's
/// rem size) or the code font (through `code_scale`,
/// `cx.typography().code_scale()`).
pub(crate) fn code_row_height(base: f32, rem_size: Pixels, code_scale: f32) -> Pixels {
    scaled_px(base, rem_size).max(px(base * code_scale))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_theme::typography::BASE_REM_PX;

    #[test]
    fn a_row_at_the_default_sizes_keeps_its_design_height() {
        assert_eq!(code_row_height(24., px(BASE_REM_PX), 1.0), px(24.));
    }

    #[test]
    fn a_row_follows_the_larger_ui_font() {
        let rem = px(BASE_REM_PX * 20. / 14.);
        assert_eq!(code_row_height(24., rem, 1.0), scaled_px(24., rem));
    }

    #[test]
    fn a_row_follows_the_larger_code_font() {
        assert_eq!(code_row_height(24., px(BASE_REM_PX), 16. / 12.), px(32.));
    }

    #[test]
    fn a_row_never_shrinks_below_the_larger_of_the_two() {
        let small_ui = px(BASE_REM_PX * 12. / 14.);
        assert_eq!(code_row_height(24., small_ui, 1.0), px(24.));
        let row = code_row_height(24., small_ui, 0.5);
        assert_eq!(row, scaled_px(24., small_ui));
    }
}
