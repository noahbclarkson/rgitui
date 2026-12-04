//! Type, size and shape tokens shared by every crate.
//!
//! - The code font (family, size and ligature features) lives in the
//!   [`Typography`] global, kept in step with the settings by
//!   [`crate::follow_settings`]. Style code text with
//!   [`crate::StyledExt::code_font_family`] (keeps the element's own size) or
//!   [`crate::StyledExt::code_text`] (also applies the code font size).
//! - [`rems_from_px`] and [`scaled_px`] size fixed rows so they grow with the
//!   UI font size instead of clipping rem-scaled text.
//! - [`Radius`] holds the three corner radii.

use gpui::{px, rems, Font, FontFallbacks, FontFeatures, Global, Pixels, Rems, SharedString};

/// The bundled family used for code when the `code_font` setting is empty.
pub const DEFAULT_CODE_FONT: &str = "Lilex";
/// The code font size, in pixels, when the setting is missing or out of range.
pub const DEFAULT_CODE_FONT_SIZE: f32 = 12.0;
/// Smallest and largest code font size the setting accepts.
pub const MIN_CODE_FONT_SIZE: u32 = 8;
pub const MAX_CODE_FONT_SIZE: u32 = 24;

/// The window rem size at the default UI font size. Every `rgitui_ui`
/// component sizes itself in rems against this, so a length written in pixels
/// for the default size scales with the UI font size when divided by it.
pub const BASE_REM_PX: f32 = 16.0;

/// A length designed as `px` pixels at the default UI font size, as rems, so
/// it grows and shrinks with the UI font size setting. Use it for the height
/// of a row that holds rem-sized text: `div().h(rems_from_px(22.))`.
pub const fn rems_from_px(px: f32) -> Rems {
    rems(px / BASE_REM_PX)
}

/// A length designed as `base` pixels at the default UI font size, scaled to
/// the window's current rem size: for code that needs `Pixels` (a
/// `uniform_list` row height, a canvas). Pass `window.rem_size()`.
pub fn scaled_px(base: f32, rem_size: Pixels) -> Pixels {
    px(base * f32::from(rem_size) / BASE_REM_PX)
}

/// Corner radii. Small for chips, badges and inputs; medium for buttons and
/// list rows; large for overlays: menus, popovers, dialogs and the palette.
pub struct Radius;

impl Radius {
    pub const SMALL: Pixels = px(4.);
    pub const MEDIUM: Pixels = px(6.);
    pub const LARGE: Pixels = px(10.);
}

/// The code font, published as a global so any crate can read it cheaply
/// during render.
pub struct Typography {
    code_font: Font,
    code_font_size: Pixels,
}

impl Global for Typography {}

impl Default for Typography {
    fn default() -> Self {
        Self::new(DEFAULT_CODE_FONT, DEFAULT_CODE_FONT_SIZE as u32, false)
    }
}

impl Typography {
    /// The code font for the given settings: `family` (empty for the default),
    /// `size` in pixels (clamped), and whether ligatures are on.
    pub fn new(family: &str, size: u32, ligatures: bool) -> Self {
        Self {
            code_font: build_code_font(family, ligatures),
            code_font_size: px(clamp_code_font_size(size)),
        }
    }

    /// Family, fallbacks and features for code, hashes and paths.
    pub fn code_font(&self) -> &Font {
        &self.code_font
    }

    /// Size of code text.
    pub fn code_font_size(&self) -> Pixels {
        self.code_font_size
    }

    /// How much larger than the default the code font is: multiply a fixed
    /// code row height by this so rows keep their proportions.
    pub fn code_scale(&self) -> f32 {
        f32::from(self.code_font_size) / DEFAULT_CODE_FONT_SIZE
    }
}

/// `size` within the accepted range, or the default for 0 (an unset field).
fn clamp_code_font_size(size: u32) -> f32 {
    if size == 0 {
        DEFAULT_CODE_FONT_SIZE
    } else {
        size.clamp(MIN_CODE_FONT_SIZE, MAX_CODE_FONT_SIZE) as f32
    }
}

/// The OpenType features for code text: contextual alternates and standard
/// ligatures switched off unless the user wants them, so `##`, `->` and `!=`
/// read as the characters in the file.
fn code_font_features(ligatures: bool) -> FontFeatures {
    if ligatures {
        FontFeatures::default()
    } else {
        FontFeatures(std::sync::Arc::new(vec![
            ("calt".into(), 0),
            ("liga".into(), 0),
        ]))
    }
}

/// Monospace families tried, in order, for characters the chosen code font
/// lacks or when it is not installed. Missing families are skipped.
fn code_font_fallbacks() -> Vec<&'static str> {
    vec![
        "Lilex",
        "JetBrains Mono",
        #[cfg(target_os = "windows")]
        "Cascadia Mono",
        #[cfg(target_os = "windows")]
        "Consolas",
        #[cfg(target_os = "macos")]
        "SF Mono",
        #[cfg(target_os = "macos")]
        "Menlo",
        #[cfg(target_os = "linux")]
        "DejaVu Sans Mono",
        #[cfg(target_os = "linux")]
        "Liberation Mono",
        "Courier New",
    ]
}

/// The code font for `family` (empty for the default), never listing the
/// family as its own fallback.
pub fn build_code_font(family: &str, ligatures: bool) -> Font {
    let primary = if family.trim().is_empty() {
        DEFAULT_CODE_FONT
    } else {
        family.trim()
    };
    let fallbacks = code_font_fallbacks()
        .into_iter()
        .filter(|fallback| *fallback != primary)
        .map(str::to_string)
        .collect();
    let mut font = gpui::font(SharedString::from(primary.to_string()));
    font.features = code_font_features(ligatures);
    font.fallbacks = Some(FontFallbacks::from_fonts(fallbacks));
    font
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_at_the_default_size_is_unchanged() {
        assert_eq!(scaled_px(22., px(BASE_REM_PX)), px(22.));
        assert_eq!(rems_from_px(22.).to_pixels(px(BASE_REM_PX)), px(22.));
    }

    #[test]
    fn a_length_grows_with_the_rem_size() {
        // Font size 20 against the default 14 gives a rem of 16 * 20 / 14.
        let rem = px(BASE_REM_PX * 20. / 14.);
        let row = scaled_px(22., rem);
        assert!((f32::from(row) - 22. * 20. / 14.).abs() < 0.01);
        assert_eq!(rems_from_px(22.).to_pixels(rem), row);
    }

    #[test]
    fn radii_grow_from_chips_to_overlays() {
        assert!(Radius::SMALL < Radius::MEDIUM && Radius::MEDIUM < Radius::LARGE);
    }

    #[test]
    fn an_empty_family_means_the_bundled_code_font() {
        let font = build_code_font("  ", false);
        assert_eq!(font.family.as_ref(), DEFAULT_CODE_FONT);
        let fallbacks = font.fallbacks.expect("fallbacks");
        assert!(!fallbacks
            .fallback_list()
            .iter()
            .any(|f| f == DEFAULT_CODE_FONT));
        assert!(fallbacks
            .fallback_list()
            .iter()
            .any(|f| f == "JetBrains Mono"));
    }

    #[test]
    fn ligatures_are_off_unless_asked_for() {
        assert_eq!(
            build_code_font("", false).features.is_calt_enabled(),
            Some(false)
        );
        assert_eq!(build_code_font("", true).features.is_calt_enabled(), None);
    }

    #[test]
    fn code_font_size_is_clamped_and_defaults_when_unset() {
        assert_eq!(Typography::new("", 0, false).code_font_size(), px(12.));
        assert_eq!(Typography::new("", 3, false).code_font_size(), px(8.));
        assert_eq!(Typography::new("", 99, false).code_font_size(), px(24.));
        assert!((Typography::new("", 18, false).code_scale() - 1.5).abs() < 1e-6);
    }
}
