use gpui::Hsla;
use serde::{Deserialize, Serialize};

/// Semantic color palette for the entire application.
/// Modeled after Zed's ThemeColors but focused on Git GUI needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeColors {
    // -- Backgrounds --
    pub background: Hsla,
    pub surface_background: Hsla,
    pub elevated_surface_background: Hsla,
    pub editor_background: Hsla,

    // -- Borders --
    pub border: Hsla,
    pub border_variant: Hsla,
    pub border_focused: Hsla,
    pub border_selected: Hsla,
    pub border_disabled: Hsla,
    pub border_transparent: Hsla,

    // -- Element states --
    pub element_background: Hsla,
    pub element_hover: Hsla,
    pub element_active: Hsla,
    pub element_selected: Hsla,
    pub element_disabled: Hsla,
    pub ghost_element_background: Hsla,
    pub ghost_element_hover: Hsla,
    pub ghost_element_active: Hsla,
    pub ghost_element_selected: Hsla,

    // -- Text --
    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_placeholder: Hsla,
    pub text_disabled: Hsla,
    pub text_accent: Hsla,

    // -- Icons --
    pub icon: Hsla,
    pub icon_muted: Hsla,
    pub icon_disabled: Hsla,
    pub icon_accent: Hsla,

    // -- Accent fill: the primary button and anything else drawn solid in
    // the accent, with the label colour that reads on it --
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_active: Hsla,
    pub on_accent: Hsla,

    // -- UI chrome --
    pub title_bar_background: Hsla,
    pub toolbar_background: Hsla,
    pub tab_bar_background: Hsla,
    pub tab_active_background: Hsla,
    pub tab_inactive_background: Hsla,
    pub status_bar_background: Hsla,
    pub panel_background: Hsla,
    pub scrollbar_thumb_background: Hsla,
    pub scrollbar_thumb_hover_background: Hsla,

    // -- Hint / badge backgrounds --
    pub hint_background: Hsla,

    // -- Version control --
    pub vc_added: Hsla,
    pub vc_modified: Hsla,
    pub vc_deleted: Hsla,
    pub vc_conflict: Hsla,
    pub vc_renamed: Hsla,
    pub vc_untracked: Hsla,

    /// The commit graph's lane colours, cycled by lane index.
    pub lanes: [Hsla; crate::palette::LANE_COUNT],
}

impl ThemeColors {
    /// The colour of graph lane `index`, cycling through [`Self::lanes`].
    pub fn lane(&self, index: usize) -> Hsla {
        self.lanes[index % self.lanes.len()]
    }
}

/// Status colors for feedback states.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusColors {
    pub error: Hsla,
    pub error_background: Hsla,
    pub warning: Hsla,
    pub warning_background: Hsla,
    pub success: Hsla,
    pub success_background: Hsla,
    pub info: Hsla,
    pub info_background: Hsla,
    pub hint: Hsla,
}

/// Semantic color enum used by UI components.
/// Maps intent to actual theme colors at render time.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Color {
    #[default]
    Default,
    Muted,
    Accent,
    Disabled,
    Placeholder,
    Error,
    Warning,
    Success,
    Info,
    Added,
    Modified,
    Deleted,
    Conflict,
    Renamed,
    Untracked,
    Custom(Hsla),
}

impl Color {
    /// Resolve this semantic color to an actual HSLA value using the current theme.
    pub fn color(&self, cx: &gpui::App) -> Hsla {
        let theme = cx.global::<crate::ThemeState>().theme();
        match self {
            Color::Default => theme.colors.text,
            Color::Muted => theme.colors.text_muted,
            Color::Accent => theme.colors.text_accent,
            Color::Disabled => theme.colors.text_disabled,
            Color::Placeholder => theme.colors.text_placeholder,
            Color::Error => theme.status.error,
            Color::Warning => theme.status.warning,
            Color::Success => theme.status.success,
            Color::Info => theme.status.info,
            Color::Added => theme.colors.vc_added,
            Color::Modified => theme.colors.vc_modified,
            Color::Deleted => theme.colors.vc_deleted,
            Color::Conflict => theme.colors.vc_conflict,
            Color::Renamed => theme.colors.vc_renamed,
            Color::Untracked => theme.colors.vc_untracked,
            Color::Custom(c) => *c,
        }
    }

    /// Resolve to an icon color (same mapping but uses icon slots where appropriate).
    pub fn icon_color(&self, cx: &gpui::App) -> Hsla {
        let theme = cx.global::<crate::ThemeState>().theme();
        match self {
            Color::Default => theme.colors.icon,
            Color::Muted => theme.colors.icon_muted,
            Color::Disabled => theme.colors.icon_disabled,
            Color::Accent => theme.colors.icon_accent,
            _ => self.color(cx),
        }
    }
}

impl From<Hsla> for Color {
    fn from(color: Hsla) -> Self {
        Color::Custom(color)
    }
}

// -- Helper functions --

/// An opaque colour from a `0xRRGGBB` literal.
pub fn rgb(hex: u32) -> Hsla {
    rgba_u8_to_hsla((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, u8::MAX)
}

/// Convert 8-bit RGBA channels to `Hsla`.
///
/// This is the conversion every colour path ends in. Callers that already hold
/// channel bytes — syntax highlighting produces one style per span — should use
/// this directly rather than formatting a hex string only to parse it back.
pub fn rgba_u8_to_hsla(r: u8, g: u8, b: u8, a: u8) -> Hsla {
    let r = r as f32 / 255.0;
    let g = g as f32 / 255.0;
    let b = b as f32 / 255.0;
    let a = a as f32 / 255.0;

    // RGB to HSL conversion
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;

    if (max - min).abs() < f32::EPSILON {
        return Hsla {
            h: 0.0,
            s: 0.0,
            l,
            a,
        };
    }

    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };

    let h = if (max - r).abs() < f32::EPSILON {
        let mut h = (g - b) / d;
        if g < b {
            h += 6.0;
        }
        h
    } else if (max - g).abs() < f32::EPSILON {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };

    Hsla {
        h: h / 6.0,
        s,
        l,
        a,
    }
}

/// Parse a hex color string strictly, returning None for invalid input.
/// Accepts: #RGB, #RGBA, #RRGGBB, #RRGGBBAA (case-insensitive).
pub fn hex_to_hsla_strict(hex: &str) -> Option<Hsla> {
    let hex = hex.trim_start_matches('#');

    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }

    // Expand a single #RGB(A) digit to its #RRGGBB(AA) byte (e.g. A → AA).
    let expand = |b: u8| -> u8 {
        let digit = match b {
            b @ b'0'..=b'9' => b - b'0',
            b @ b'A'..=b'F' => b - b'A' + 10,
            b @ b'a'..=b'f' => b - b'a' + 10,
            _ => 0,
        };
        digit * 17
    };

    let bytes = hex.as_bytes();
    let (r, g, b, a) = match hex.len() {
        3 => (
            expand(bytes[0]),
            expand(bytes[1]),
            expand(bytes[2]),
            u8::MAX,
        ),
        4 => (
            expand(bytes[0]),
            expand(bytes[1]),
            expand(bytes[2]),
            expand(bytes[3]),
        ),
        6 => (
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
            u8::MAX,
        ),
        8 => (
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
            u8::from_str_radix(&hex[6..8], 16).ok()?,
        ),
        _ => return None,
    };

    Some(rgba_u8_to_hsla(r, g, b, a))
}

/// Parse a hex color string into an Hsla value, returning opaque black for invalid input.
/// Accepts #RGB, #RGBA, #RRGGBB, #RRGGBBAA (case-insensitive).
pub fn hex_to_hsla(hex: &str) -> Hsla {
    hex_to_hsla_strict(hex).unwrap_or(Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: 1.0,
    })
}

/// Serialize an Hsla value to a hex string (#RRGGBB or #RRGGBBAA).
/// Alpha is included only when it is not fully opaque (a < 1.0).
pub fn hsla_to_hex(color: Hsla) -> String {
    // HSL to RGB
    let h = color.h;
    let s = color.s;
    let l = color.l;

    if s.abs() < f32::EPSILON {
        let r = (l * 255.0).round() as u8;
        let g = (l * 255.0).round() as u8;
        let b = (l * 255.0).round() as u8;
        if (color.a - 1.0).abs() < f32::EPSILON {
            format!("#{:02x}{:02x}{:02x}", r, g, b)
        } else {
            format!(
                "#{:02x}{:02x}{:02x}{:02x}",
                r,
                g,
                b,
                (color.a * 255.0).round() as u8
            )
        }
    } else {
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;

        let r = hue_to_rgb(p, q, h + 1.0 / 3.0);
        let g = hue_to_rgb(p, q, h);
        let b = hue_to_rgb(p, q, h - 1.0 / 3.0);

        let r = (r * 255.0).round() as u8;
        let g = (g * 255.0).round() as u8;
        let b = (b * 255.0).round() as u8;

        if (color.a - 1.0).abs() < f32::EPSILON {
            format!("#{:02x}{:02x}{:02x}", r, g, b)
        } else {
            format!(
                "#{:02x}{:02x}{:02x}{:02x}",
                r,
                g,
                b,
                (color.a * 255.0).round() as u8
            )
        }
    }
}

fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        return p + (q - p) * 6.0 * t;
    }
    if t < 1.0 / 2.0 {
        return q;
    }
    if t < 2.0 / 3.0 {
        return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
    }
    p
}

/// The default theme's colours, for tests and previews that need a theme
/// without an `App`.
pub fn catppuccin_mocha_colors() -> ThemeColors {
    crate::palette::derive(&crate::builtin::catppuccin_mocha(), crate::Appearance::Dark).0
}

/// The default theme's status colours; see [`catppuccin_mocha_colors`].
pub fn catppuccin_mocha_status() -> StatusColors {
    crate::palette::derive(&crate::builtin::catppuccin_mocha(), crate::Appearance::Dark).1
}

/// The default theme's colour for graph lane `index`, for code that has no
/// `App` at hand. Inside a render or paint closure use
/// `cx.colors().lane(index)`, which follows the active theme.
pub fn lane_color(index: usize) -> Hsla {
    static LANES: std::sync::OnceLock<[Hsla; crate::palette::LANE_COUNT]> =
        std::sync::OnceLock::new();
    let lanes = LANES.get_or_init(|| catppuccin_mocha_colors().lanes);
    lanes[index % lanes.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── hex_to_hsla ────────────────────────────────────────────────

    fn approx_eq(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    /// The byte path and the hex path must agree exactly — syntax highlighting
    /// uses the former, JSON theme loading the latter.
    #[test]
    fn rgba_u8_matches_hex_parsing() {
        let cases: &[(u8, u8, u8, u8)] = &[
            (0, 0, 0, 255),
            (255, 255, 255, 255),
            (255, 0, 0, 255),
            (0, 255, 0, 255),
            (0, 0, 255, 255),
            (18, 52, 86, 120),
            (200, 130, 65, 255),
            (7, 7, 7, 1),
        ];

        for &(r, g, b, a) in cases {
            let from_bytes = rgba_u8_to_hsla(r, g, b, a);
            let from_hex = hex_to_hsla(&format!("#{r:02x}{g:02x}{b:02x}{a:02x}"));
            assert!(
                approx_eq(from_bytes.h, from_hex.h)
                    && approx_eq(from_bytes.s, from_hex.s)
                    && approx_eq(from_bytes.l, from_hex.l)
                    && approx_eq(from_bytes.a, from_hex.a),
                "mismatch for ({r},{g},{b},{a}): {from_bytes:?} vs {from_hex:?}"
            );
        }
    }

    #[test]
    fn hex_pure_red_rgb() {
        // #FF0000 → RGB(1,0,0) → HSL(0°, 100%, 50%)
        let c = hex_to_hsla("#FF0000");
        assert!(approx_eq(c.h, 0.0));
        assert!(approx_eq(c.s, 1.0));
        assert!(approx_eq(c.l, 0.5));
        assert!(approx_eq(c.a, 1.0));
    }

    #[test]
    fn hex_pure_green_rgb() {
        // #00FF00 → HSL(120°/360=0.333…, 100%, 50%)
        let c = hex_to_hsla("#00FF00");
        assert!(approx_eq(c.h, 1.0 / 3.0));
        assert!(approx_eq(c.s, 1.0));
        assert!(approx_eq(c.l, 0.5));
    }

    #[test]
    fn hex_pure_blue_rgb() {
        // #0000FF → HSL(240°/360=0.666…, 100%, 50%)
        let c = hex_to_hsla("#0000FF");
        assert!(approx_eq(c.h, 2.0 / 3.0));
        assert!(approx_eq(c.s, 1.0));
        assert!(approx_eq(c.l, 0.5));
    }

    #[test]
    fn hex_white() {
        // #FFFFFF → grey (s=0), l=1
        let c = hex_to_hsla("#FFFFFF");
        assert!(approx_eq(c.l, 1.0));
        assert!(approx_eq(c.s, 0.0));
        assert!(approx_eq(c.a, 1.0));
    }

    #[test]
    fn hex_black() {
        // #000000 → l=0
        let c = hex_to_hsla("#000000");
        assert!(approx_eq(c.l, 0.0));
        assert!(approx_eq(c.a, 1.0));
    }

    #[test]
    fn hex_with_alpha_ff() {
        // #FF0000FF → full opacity red
        let c = hex_to_hsla("#FF0000FF");
        assert!(approx_eq(c.a, 1.0));
    }

    #[test]
    fn hex_with_alpha_80() {
        // #FFFFFF80 → ~50% opacity white
        let c = hex_to_hsla("#FFFFFF80");
        assert!(approx_eq(c.a, 0x80 as f32 / 255.0));
    }

    #[test]
    fn hex_lowercase_digits() {
        // Should work case-insensitively (upper octets accepted since from_str_radix handles both)
        let upper = hex_to_hsla("#AABBCC");
        let lower = hex_to_hsla("#aabbcc");
        assert!(approx_eq(upper.h, lower.h));
        assert!(approx_eq(upper.s, lower.s));
        assert!(approx_eq(upper.l, lower.l));
    }

    #[test]
    fn hex_without_hash_prefix() {
        // hex_to_hsla trims '#' if present; input without '#' should also work
        let with = hex_to_hsla("#FF0000");
        let without = hex_to_hsla("FF0000");
        assert!(approx_eq(with.h, without.h));
        assert!(approx_eq(with.s, without.s));
        assert!(approx_eq(with.l, without.l));
    }

    #[test]
    fn hex_invalid_length_fallback_black() {
        // 5-digit hex is not a recognised length → (0, 0, 0, 1.0) fallback
        let c = hex_to_hsla("#ABCDE");
        assert!(approx_eq(c.h, 0.0));
        assert!(approx_eq(c.s, 0.0));
        assert!(approx_eq(c.l, 0.0));
        assert!(approx_eq(c.a, 1.0));
    }

    #[test]
    fn hex_empty_fallback_black() {
        let c = hex_to_hsla("");
        assert!(approx_eq(c.a, 1.0));
        assert!(approx_eq(c.l, 0.0));
    }

    // ── hex_to_hsla_strict ─────────────────────────────────────────

    #[test]
    fn hex_strict_valid_6_digit() {
        let c = hex_to_hsla_strict("#FF0000").unwrap();
        assert!(approx_eq(c.h, 0.0));
        assert!(approx_eq(c.s, 1.0));
        assert!(approx_eq(c.l, 0.5));
        assert!(approx_eq(c.a, 1.0));
    }

    #[test]
    fn hex_strict_valid_8_digit_with_alpha() {
        let c = hex_to_hsla_strict("#FF000080").unwrap();
        assert!(approx_eq(c.h, 0.0));
        assert!(approx_eq(c.s, 1.0));
        assert!(approx_eq(c.l, 0.5));
        assert!(approx_eq(c.a, 128.0 / 255.0));
    }

    #[test]
    fn hex_strict_valid_3_digit() {
        // #ABC → A=10→170, B=11→187, C=12→204 (each ×17)
        // max=204, min=170 → l≈0.733, s≈0.063 (near-grey, slightly blue-ish)
        let c = hex_to_hsla_strict("#ABC").unwrap();
        assert!(approx_eq(c.a, 1.0));
        // Just verify it's a valid color (h,s,l in [0,1])
        assert!(c.h >= 0.0 && c.h <= 1.0);
        assert!(c.s >= 0.0 && c.s <= 1.0);
        assert!(c.l >= 0.0 && c.l <= 1.0);
    }

    #[test]
    fn hex_strict_valid_4_digit() {
        let c = hex_to_hsla_strict("#ABCD").unwrap();
        // A=10→170, B=11→187, C=12→204, D=13→221
        // R=170, G=187, B=204, A=221
        assert!(approx_eq(c.a, 221.0 / 255.0));
    }

    #[test]
    fn hex_strict_invalid_garbage_returns_none() {
        assert!(hex_to_hsla_strict("garbage").is_none());
        assert!(hex_to_hsla_strict("xyz123").is_none());
        assert!(hex_to_hsla_strict("#XYZ").is_none());
    }

    #[test]
    fn hex_strict_invalid_length_returns_none() {
        assert!(hex_to_hsla_strict("#AB").is_none()); // 2 chars
        assert!(hex_to_hsla_strict("#AB123").is_none()); // 5 chars
        assert!(hex_to_hsla_strict("#AB1234567").is_none()); // 9 chars
    }

    #[test]
    fn hex_strict_empty_returns_none() {
        assert!(hex_to_hsla_strict("").is_none());
        assert!(hex_to_hsla_strict("#").is_none());
    }

    #[test]
    fn hex_strict_no_hash_prefix_works() {
        let c = hex_to_hsla_strict("FF0000").unwrap();
        assert!(approx_eq(c.h, 0.0));
        assert!(approx_eq(c.s, 1.0));
    }

    #[test]
    fn hex_strict_roundtrip_red() {
        let c = hex_to_hsla_strict("#FF0000").unwrap();
        let hex = hsla_to_hex(c);
        assert_eq!(&hex, "#ff0000");
    }

    #[test]
    fn hex_strict_roundtrip_catppuccin_mocha_background() {
        let c = hex_to_hsla_strict("#1e1e2e").unwrap();
        let reloaded = hex_to_hsla_strict(&hsla_to_hex(c));
        assert!(reloaded.is_some());
        assert!(approx_eq(reloaded.unwrap().l, c.l));
    }

    // ── lanes ──────────────────────────────────────────────────────

    #[test]
    fn lanes_wrap_modulo_their_count() {
        let colors = catppuccin_mocha_colors();
        let n = colors.lanes.len();
        assert_eq!(colors.lane(0), colors.lane(n));
        assert_eq!(lane_color(1), lane_color(n + 1));
        assert!(colors.lanes.iter().all(|lane| approx_eq(lane.a, 1.0)));
    }

    // ── high contrast dark ─────────────────────────────────────────

    fn high_contrast_dark() -> crate::Theme {
        crate::builtin_theme("High Contrast Dark").expect("built in")
    }

    #[test]
    fn high_contrast_dark_is_white_on_black() {
        let colors = high_contrast_dark().colors;
        assert!(approx_eq(colors.text.s, 0.0) && approx_eq(colors.text.l, 1.0));
        assert!(approx_eq(colors.background.l, 0.0));
        assert!(approx_eq(colors.background.a, 1.0));
    }

    #[test]
    fn high_contrast_dark_file_states_are_saturated_and_distinct() {
        let colors = high_contrast_dark().colors;
        for c in [colors.vc_added, colors.vc_modified, colors.vc_deleted] {
            assert!(approx_eq(c.s, 1.0) && approx_eq(c.a, 1.0));
        }
        assert_ne!(colors.vc_added.h, colors.vc_modified.h);
        assert_ne!(colors.vc_modified.h, colors.vc_deleted.h);
        assert_ne!(colors.vc_added.h, colors.vc_deleted.h);
    }

    // ── hsla_to_hex ──────────────────────────────────────────────

    fn approx_eq_f32(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn hsla_to_hex_roundtrip_red() {
        // #FF0000 → hex_to_hsla → hsla_to_hex → #ff0000 (6-char, fully opaque)
        let c = super::hex_to_hsla("#FF0000");
        let hex = super::hsla_to_hex(c);
        assert_eq!(hex.len(), 7); // # + 6 hex chars
        assert_eq!(&hex[..7], "#ff0000");
    }

    #[test]
    fn hsla_to_hex_roundtrip_with_alpha() {
        // #FFFFFF80 → hex_to_hsla → hsla_to_hex → #ffffff80 (8-char with alpha)
        let c = super::hex_to_hsla("#FFFFFF80");
        let hex = super::hsla_to_hex(c);
        assert_eq!(hex.len(), 9); // # + 8 hex chars
        assert_eq!(&hex[..7], "#ffffff");
        assert!(hex.ends_with("80") || hex.ends_with("7f"));
    }

    #[test]
    fn hsla_to_hex_preserves_black() {
        let c = super::hex_to_hsla("#000000");
        let hex = super::hsla_to_hex(c);
        assert_eq!(&hex, "#000000");
    }

    #[test]
    fn hsla_to_hex_preserves_white() {
        let c = super::hex_to_hsla("#FFFFFF");
        let hex = super::hsla_to_hex(c);
        assert_eq!(&hex, "#ffffff");
    }

    #[test]
    fn hsla_to_hex_roundtrip_catppuccin_mocha() {
        // HSL → hex → HSL roundtrip for non-pure colors.
        // Saturation may drift slightly due to floating-point HSL↔RGB conversion.
        // We only check that hue and lightness are preserved within 0.02 tolerance.
        let mocha = super::catppuccin_mocha_colors();
        let bg_hex = super::hsla_to_hex(mocha.background);
        let reloaded = super::hex_to_hsla(&bg_hex);
        assert!(
            approx_eq_f32(reloaded.l, mocha.background.l),
            "lightness drifted: expected {}, got {}",
            mocha.background.l,
            reloaded.l
        );
        // Alpha should always be 1.0 for fully-opaque colors
        assert!(approx_eq_f32(reloaded.a, 1.0));
    }

    #[test]
    fn hsla_to_hex_transparent_alpha_omitted() {
        // Fully opaque (a=1.0) → 6-char output (no alpha suffix)
        let c = super::hex_to_hsla("#123456");
        assert!(approx_eq_f32(c.a, 1.0));
        let hex = super::hsla_to_hex(c);
        assert_eq!(hex.len(), 7);
    }

    #[test]
    fn hsla_to_hex_non_opaque_alpha_included() {
        // Non-1.0 alpha → 9-char output with alpha suffix
        let c = super::hex_to_hsla("#123456AB");
        assert!(!approx_eq_f32(c.a, 1.0));
        let hex = super::hsla_to_hex(c);
        assert_eq!(hex.len(), 9);
    }
}
