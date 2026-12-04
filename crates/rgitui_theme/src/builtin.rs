//! The built-in themes, each written as the palette it is designed from.
//!
//! Colours are given as hex so they can be checked against the palette each
//! theme names. [`crate::palette::derive`] produces the rest, and lifts any
//! colour that would fall below the legibility floors, so a palette here only
//! has to say what the theme looks like.

use std::sync::Arc;

use gpui::Hsla;

use crate::colors::rgb;
use crate::palette::ThemePalette;
use crate::theme::{Appearance, Theme};

/// The default dark theme, and the fallback when a saved name is unknown.
pub const DEFAULT_DARK_THEME: &str = "Catppuccin Mocha";
/// The default light theme for the Auto and Light appearance modes.
pub const DEFAULT_LIGHT_THEME: &str = "Catppuccin Latte";

/// A colour from hue in degrees and saturation and lightness in percent, for
/// the themes of our own that are not taken from a published palette.
fn hsl(h: f32, s: f32, l: f32) -> Hsla {
    Hsla {
        h: h / 360.0,
        s: s / 100.0,
        l: l / 100.0,
        a: 1.0,
    }
}

/// `hex` at alpha `a`.
fn rgba(hex: u32, a: f32) -> Hsla {
    Hsla { a, ..rgb(hex) }
}

fn lanes(hex: [u32; crate::palette::LANE_COUNT]) -> [Hsla; crate::palette::LANE_COUNT] {
    hex.map(rgb)
}

/// The palette fields every theme spells out, in one call, so each theme
/// below reads as a table.
struct Spec {
    background: u32,
    surface: u32,
    panel: u32,
    elevated: u32,
    border: Hsla,
    border_variant: u32,
    text: [u32; 4],
    accent: u32,
    /// Error, warning, success, info.
    status: [u32; 4],
    /// Added, modified, deleted, conflict, renamed, untracked.
    vc: [u32; 6],
    lanes: [u32; crate::palette::LANE_COUNT],
}

impl Spec {
    fn palette(self) -> ThemePalette {
        let [text, text_muted, text_placeholder, text_disabled] = self.text.map(rgb);
        let [error, warning, success, info] = self.status.map(rgb);
        let [added, modified, deleted, conflict, renamed, untracked] = self.vc.map(rgb);
        ThemePalette {
            background: rgb(self.background),
            surface: rgb(self.surface),
            panel: rgb(self.panel),
            elevated: rgb(self.elevated),
            border: self.border,
            border_variant: rgb(self.border_variant),
            text,
            text_muted,
            text_placeholder,
            text_disabled,
            accent: rgb(self.accent),
            error,
            warning,
            success,
            info,
            added,
            modified,
            deleted,
            conflict,
            renamed,
            untracked,
            lanes: lanes(self.lanes),
            state_strength: 1.0,
        }
    }
}

/// Catppuccin Mocha: <https://catppuccin.com/palette>.
pub fn catppuccin_mocha() -> ThemePalette {
    Spec {
        background: 0x11111b,  // crust
        surface: 0x181825,     // mantle
        panel: 0x1e1e2e,       // base
        elevated: 0x313244,    // surface0
        border: rgb(0x45475a), // surface1
        border_variant: 0x313244,
        text: [0xcdd6f4, 0xa6adc8, 0x7f849c, 0x6c7086], // text, subtext0, overlay1, overlay0
        accent: 0xcba6f7,                               // mauve
        status: [0xf38ba8, 0xf9e2af, 0xa6e3a1, 0x89b4fa],
        vc: [0xa6e3a1, 0xf9e2af, 0xf38ba8, 0xfab387, 0x89b4fa, 0x94e2d5],
        lanes: [
            0xcba6f7, 0x89b4fa, 0xa6e3a1, 0xfab387, 0xf38ba8, 0x94e2d5, 0xf9e2af, 0xf5c2e7,
        ],
    }
    .palette()
}

/// Catppuccin Macchiato.
fn catppuccin_macchiato() -> ThemePalette {
    Spec {
        background: 0x181926,
        surface: 0x1e2030,
        panel: 0x24273a,
        elevated: 0x363a4f,
        border: rgb(0x494d64),
        border_variant: 0x363a4f,
        text: [0xcad3f5, 0xa5adcb, 0x8087a2, 0x6e738d],
        accent: 0xc6a0f6,
        status: [0xed8796, 0xeed49f, 0xa6da95, 0x8aadf4],
        vc: [0xa6da95, 0xeed49f, 0xed8796, 0xf5a97f, 0x8aadf4, 0x8bd5ca],
        lanes: [
            0xc6a0f6, 0x8aadf4, 0xa6da95, 0xf5a97f, 0xed8796, 0x8bd5ca, 0xeed49f, 0xf5bde6,
        ],
    }
    .palette()
}

/// Catppuccin Frappé.
fn catppuccin_frappe() -> ThemePalette {
    Spec {
        background: 0x232634,
        surface: 0x292c3c,
        panel: 0x303446,
        elevated: 0x414559,
        border: rgb(0x51576d),
        border_variant: 0x414559,
        text: [0xc6d0f5, 0xa5adce, 0x838ba7, 0x737994],
        accent: 0xca9ee6,
        status: [0xe78284, 0xe5c890, 0xa6d189, 0x8caaee],
        vc: [0xa6d189, 0xe5c890, 0xe78284, 0xef9f76, 0x8caaee, 0x81c8be],
        lanes: [
            0xca9ee6, 0x8caaee, 0xa6d189, 0xef9f76, 0xe78284, 0x81c8be, 0xe5c890, 0xf4b8e4,
        ],
    }
    .palette()
}

/// Catppuccin Latte.
fn catppuccin_latte() -> ThemePalette {
    Spec {
        background: 0xdce0e8, // crust
        surface: 0xe6e9ef,    // mantle
        panel: 0xeff1f5,      // base
        elevated: 0xe6e9ef,
        border: rgb(0xbcc0cc), // surface1
        border_variant: 0xccd0da,
        text: [0x4c4f69, 0x6c6f85, 0x8c8fa1, 0x9ca0b0],
        accent: 0x8839ef,
        status: [0xd20f39, 0xdf8e1d, 0x40a02b, 0x1e66f5],
        vc: [0x40a02b, 0xdf8e1d, 0xd20f39, 0xfe640b, 0x1e66f5, 0x179299],
        lanes: [
            0x8839ef, 0x1e66f5, 0x40a02b, 0xfe640b, 0xd20f39, 0x179299, 0xdf8e1d, 0xea76cb,
        ],
    }
    .palette()
}

/// One Dark, from Atom.
fn one_dark() -> ThemePalette {
    Spec {
        background: 0x21252b,
        surface: 0x21252b,
        panel: 0x282c34,
        elevated: 0x2c313a,
        border: rgb(0x3b4048),
        border_variant: 0x2c323c,
        text: [0xabb2bf, 0x7f848e, 0x636d83, 0x5c6370],
        accent: 0x61afef,
        status: [0xe06c75, 0xe5c07b, 0x98c379, 0x61afef],
        vc: [0x98c379, 0xe5c07b, 0xe06c75, 0xd19a66, 0x56b6c2, 0xc678dd],
        lanes: [
            0x61afef, 0xc678dd, 0x98c379, 0xd19a66, 0xe06c75, 0x56b6c2, 0xe5c07b, 0xbe5046,
        ],
    }
    .palette()
}

/// One Light, from Atom.
fn one_light() -> ThemePalette {
    Spec {
        background: 0xeaeaeb,
        surface: 0xf0f0f1,
        panel: 0xfafafa,
        elevated: 0xffffff,
        border: rgb(0xdbdbdc),
        border_variant: 0xe5e5e6,
        text: [0x383a42, 0x696c77, 0xa0a1a7, 0xa0a1a7],
        accent: 0x4078f2,
        status: [0xe45649, 0xc18401, 0x50a14f, 0x4078f2],
        vc: [0x50a14f, 0xc18401, 0xe45649, 0x986801, 0x0184bc, 0xa626a4],
        lanes: [
            0x4078f2, 0xa626a4, 0x50a14f, 0x986801, 0xe45649, 0x0184bc, 0xc18401, 0xca1243,
        ],
    }
    .palette()
}

/// GitHub Dark, from Primer.
fn github_dark() -> ThemePalette {
    Spec {
        background: 0x0d1117,
        surface: 0x161b22,
        panel: 0x0d1117,
        elevated: 0x1c2128,
        border: rgb(0x30363d),
        border_variant: 0x21262d,
        text: [0xc9d1d9, 0x8b949e, 0x6e7681, 0x484f58],
        accent: 0x58a6ff,
        status: [0xf85149, 0xd29922, 0x3fb950, 0x58a6ff],
        vc: [0x3fb950, 0xd29922, 0xf85149, 0xdb6d28, 0x58a6ff, 0x8b949e],
        lanes: [
            0x58a6ff, 0xbc8cff, 0x3fb950, 0xdb6d28, 0xf85149, 0x39c5cf, 0xd29922, 0xdb61a2,
        ],
    }
    .palette()
}

/// GitHub Light, from Primer.
fn github_light() -> ThemePalette {
    Spec {
        background: 0xf6f8fa,
        surface: 0xf6f8fa,
        panel: 0xffffff,
        elevated: 0xffffff,
        border: rgb(0xd0d7de),
        border_variant: 0xd8dee4,
        text: [0x1f2328, 0x656d76, 0x6e7781, 0x8c959f],
        accent: 0x0969da,
        status: [0xcf222e, 0x9a6700, 0x1a7f37, 0x0969da],
        vc: [0x1a7f37, 0x9a6700, 0xcf222e, 0xbc4c00, 0x0969da, 0x656d76],
        lanes: [
            0x0969da, 0x8250df, 0x1a7f37, 0xbc4c00, 0xcf222e, 0x1b7c83, 0x9a6700, 0xbf3989,
        ],
    }
    .palette()
}

/// Dracula: <https://draculatheme.com/contribute>.
fn dracula() -> ThemePalette {
    Spec {
        background: 0x21222c,
        surface: 0x21222c,
        panel: 0x282a36,
        elevated: 0x343746,
        border: rgb(0x44475a),
        border_variant: 0x343746,
        text: [0xf8f8f2, 0xbfbfbf, 0x6272a4, 0x44475a],
        accent: 0xbd93f9,
        status: [0xff5555, 0xf1fa8c, 0x50fa7b, 0x8be9fd],
        vc: [0x50fa7b, 0xf1fa8c, 0xff5555, 0xffb86c, 0x8be9fd, 0x6272a4],
        lanes: [
            0xbd93f9, 0x8be9fd, 0x50fa7b, 0xffb86c, 0xff79c6, 0xff5555, 0xf1fa8c, 0x6272a4,
        ],
    }
    .palette()
}

/// Tokyo Night: <https://github.com/folke/tokyonight.nvim>.
fn tokyo_night() -> ThemePalette {
    Spec {
        background: 0x16161e,
        surface: 0x16161e,
        panel: 0x1a1b26,
        elevated: 0x1f2335,
        border: rgb(0x3b4261),
        border_variant: 0x292e42,
        text: [0xc0caf5, 0xa9b1d6, 0x737aa2, 0x545c7e],
        accent: 0x7aa2f7,
        status: [0xf7768e, 0xe0af68, 0x9ece6a, 0x7dcfff],
        vc: [0x9ece6a, 0xe0af68, 0xf7768e, 0xff9e64, 0x7dcfff, 0x73daca],
        lanes: [
            0x7aa2f7, 0xbb9af7, 0x9ece6a, 0xff9e64, 0xf7768e, 0x73daca, 0xe0af68, 0x2ac3de,
        ],
    }
    .palette()
}

/// Nord: <https://www.nordtheme.com/docs/colors-and-palettes>. Nord has no
/// muted text tone, so the muted and placeholder levels sit between nord4
/// and nord3.
fn nord() -> ThemePalette {
    Spec {
        background: 0x2e3440,
        surface: 0x2e3440,
        panel: 0x2e3440,
        elevated: 0x3b4252,
        border: rgb(0x434c5e),
        border_variant: 0x3b4252,
        text: [0xd8dee9, 0x9ba3b2, 0x7b88a1, 0x616e88],
        accent: 0x88c0d0,
        status: [0xbf616a, 0xebcb8b, 0xa3be8c, 0x81a1c1],
        vc: [0xa3be8c, 0xebcb8b, 0xbf616a, 0xd08770, 0x81a1c1, 0x8fbcbb],
        lanes: [
            0x88c0d0, 0xb48ead, 0xa3be8c, 0xd08770, 0xbf616a, 0x8fbcbb, 0xebcb8b, 0x5e81ac,
        ],
    }
    .palette()
}

/// Gruvbox, dark medium: <https://github.com/morhetz/gruvbox>.
fn gruvbox_dark() -> ThemePalette {
    Spec {
        background: 0x1d2021,
        surface: 0x1d2021,
        panel: 0x282828,
        elevated: 0x32302f,
        border: rgb(0x504945),
        border_variant: 0x3c3836,
        text: [0xebdbb2, 0xbdae93, 0xa89984, 0x7c6f64],
        accent: 0x83a598,
        status: [0xfb4934, 0xfabd2f, 0xb8bb26, 0x83a598],
        vc: [0xb8bb26, 0xfabd2f, 0xfb4934, 0xfe8019, 0x83a598, 0x8ec07c],
        lanes: [
            0x83a598, 0xd3869b, 0xb8bb26, 0xfe8019, 0xfb4934, 0x8ec07c, 0xfabd2f, 0x458588,
        ],
    }
    .palette()
}

/// Gruvbox, light medium.
fn gruvbox_light() -> ThemePalette {
    Spec {
        background: 0xebdbb2,
        surface: 0xf2e5bc,
        panel: 0xfbf1c7,
        elevated: 0xf9f5d7,
        border: rgb(0xd5c4a1),
        border_variant: 0xebdbb2,
        text: [0x3c3836, 0x665c54, 0x7c6f64, 0xa89984],
        accent: 0x076678,
        status: [0x9d0006, 0xb57614, 0x79740e, 0x076678],
        vc: [0x79740e, 0xb57614, 0x9d0006, 0xaf3a03, 0x076678, 0x427b58],
        lanes: [
            0x076678, 0x8f3f71, 0x79740e, 0xaf3a03, 0x9d0006, 0x427b58, 0xb57614, 0x458588,
        ],
    }
    .palette()
}

const SOLARIZED_ACCENTS: [u32; 4] = [0xdc322f, 0xb58900, 0x859900, 0x268bd2];
const SOLARIZED_VC: [u32; 6] = [0x859900, 0xb58900, 0xdc322f, 0xcb4b16, 0x268bd2, 0x2aa198];
const SOLARIZED_LANES: [u32; crate::palette::LANE_COUNT] = [
    0x268bd2, 0x6c71c4, 0x859900, 0xcb4b16, 0xdc322f, 0x2aa198, 0xb58900, 0xd33682,
];

/// Solarized dark: <https://ethanschoonover.com/solarized/>. Borders are
/// base01 at partial strength: at full strength every divider shouts.
fn solarized_dark() -> ThemePalette {
    Spec {
        background: 0x002b36,
        surface: 0x002b36,
        panel: 0x002b36,
        elevated: 0x073642,
        border: rgba(0x586e75, 0.55),
        border_variant: 0x073642,
        text: [0x93a1a1, 0x839496, 0x657b83, 0x586e75],
        accent: 0x268bd2,
        status: SOLARIZED_ACCENTS,
        vc: SOLARIZED_VC,
        lanes: SOLARIZED_LANES,
    }
    .palette()
}

/// Solarized light.
fn solarized_light() -> ThemePalette {
    Spec {
        background: 0xeee8d5,
        surface: 0xeee8d5,
        panel: 0xfdf6e3,
        elevated: 0xfdf6e3,
        border: rgba(0x93a1a1, 0.6),
        border_variant: 0xeee8d5,
        text: [0x586e75, 0x657b83, 0x839496, 0x93a1a1],
        accent: 0x268bd2,
        status: SOLARIZED_ACCENTS,
        vc: SOLARIZED_VC,
        lanes: SOLARIZED_LANES,
    }
    .palette()
}

/// Rosé Pine: <https://rosepinetheme.com/palette/>. Version-control colours
/// follow the palette's own git mapping (foam, rose, love, pine).
fn rose_pine() -> ThemePalette {
    Spec {
        background: 0x191724, // base
        surface: 0x1f1d2e,    // surface
        panel: 0x191724,
        elevated: 0x26233a, // overlay
        border: rgb(0x403d52),
        border_variant: 0x21202e,
        text: [0xe0def4, 0x908caa, 0x6e6a86, 0x524f67],
        accent: 0xc4a7e7, // iris
        status: [0xeb6f92, 0xf6c177, 0x9ccfd8, 0xc4a7e7],
        vc: [0x9ccfd8, 0xebbcba, 0xeb6f92, 0xf6c177, 0x31748f, 0x908caa],
        lanes: [
            0xc4a7e7, 0x9ccfd8, 0xf6c177, 0xeb6f92, 0xebbcba, 0x31748f, 0x908caa, 0xe0def4,
        ],
    }
    .palette()
}

/// Rosé Pine Dawn.
fn rose_pine_dawn() -> ThemePalette {
    Spec {
        background: 0xf2e9e1,
        surface: 0xfffaf3,
        panel: 0xfaf4ed,
        elevated: 0xfffaf3,
        border: rgb(0xdfdad9),
        border_variant: 0xf4ede8,
        text: [0x575279, 0x797593, 0x9893a5, 0x9893a5],
        accent: 0x907aa9,
        status: [0xb4637a, 0xea9d34, 0x286983, 0x56949f],
        vc: [0x56949f, 0xd7827e, 0xb4637a, 0xea9d34, 0x286983, 0x797593],
        lanes: [
            0x907aa9, 0x56949f, 0xea9d34, 0xb4637a, 0xd7827e, 0x286983, 0x797593, 0x575279,
        ],
    }
    .palette()
}

/// Everforest, dark medium: <https://github.com/sainnhe/everforest>.
fn everforest_dark() -> ThemePalette {
    Spec {
        background: 0x232a2e,
        surface: 0x232a2e,
        panel: 0x2d353b,
        elevated: 0x343f44,
        border: rgb(0x475258),
        border_variant: 0x3d484d,
        text: [0xd3c6aa, 0x9da9a0, 0x859289, 0x7a8478],
        accent: 0xa7c080,
        status: [0xe67e80, 0xdbbc7f, 0xa7c080, 0x7fbbb3],
        vc: [0xa7c080, 0xdbbc7f, 0xe67e80, 0xe69875, 0x7fbbb3, 0x83c092],
        lanes: [
            0xa7c080, 0x7fbbb3, 0xd699b6, 0xe69875, 0xe67e80, 0x83c092, 0xdbbc7f, 0x9da9a0,
        ],
    }
    .palette()
}

/// Ayu Mirage: <https://github.com/ayu-theme/ayu-colors>.
fn ayu_mirage() -> ThemePalette {
    Spec {
        background: 0x1f2430,
        surface: 0x1f2430,
        panel: 0x242936,
        elevated: 0x282e3b,
        border: rgb(0x171b24),
        border_variant: 0x171b24,
        text: [0xcccac2, 0x8a9199, 0x6e7c8f, 0x5c6773],
        accent: 0xffcc66,
        status: [0xff6666, 0xffd173, 0x87d96c, 0x73d0ff],
        vc: [0x87d96c, 0x80bfff, 0xf27983, 0xffad66, 0x73d0ff, 0x95e6cb],
        lanes: [
            0xffcc66, 0x73d0ff, 0x87d96c, 0xffad66, 0xf28779, 0x95e6cb, 0xdfbfff, 0x5ccfe6,
        ],
    }
    .palette()
}

/// Cream & Blue: near-paper surfaces with a cyan-blue accent, a more formal
/// alternative to Catppuccin Latte.
fn cream_blue() -> ThemePalette {
    let accent = hsl(205.0, 72.0, 40.0);
    let red = hsl(8.0, 65.0, 50.0);
    let yellow = hsl(38.0, 78.0, 38.0);
    let green = hsl(150.0, 48.0, 38.0);
    let orange = hsl(22.0, 80.0, 48.0);
    let teal = hsl(190.0, 55.0, 38.0);
    ThemePalette {
        background: hsl(40.0, 40.0, 90.0),
        surface: hsl(40.0, 48.0, 93.0),
        panel: hsl(40.0, 55.0, 96.0),
        elevated: hsl(40.0, 48.0, 93.0),
        border: hsl(220.0, 10.0, 86.0),
        border_variant: hsl(220.0, 12.0, 92.0),
        text: hsl(220.0, 25.0, 14.0),
        text_muted: hsl(220.0, 10.0, 36.0),
        text_placeholder: hsl(220.0, 7.0, 50.0),
        text_disabled: hsl(220.0, 7.0, 65.0),
        accent,
        error: red,
        warning: yellow,
        success: green,
        info: accent,
        added: green,
        modified: yellow,
        deleted: red,
        conflict: orange,
        renamed: accent,
        untracked: teal,
        lanes: [
            accent,
            hsl(270.0, 45.0, 50.0),
            green,
            orange,
            red,
            teal,
            yellow,
            hsl(330.0, 55.0, 45.0),
        ],
        state_strength: 1.0,
    }
}

/// Graphite: neutral greys with one restrained steel-blue accent, for people
/// who want the interface to step back from the content.
fn graphite_dark() -> ThemePalette {
    Spec {
        background: 0x141517,
        surface: 0x18191c,
        panel: 0x1c1d20,
        elevated: 0x232428,
        border: rgb(0x34363b),
        border_variant: 0x27292d,
        text: [0xe4e5e7, 0xa2a5ab, 0x85888f, 0x62656b],
        accent: 0x7c9fc9,
        status: [0xe06c6c, 0xd9a84e, 0x6cbf84, 0x7c9fc9],
        vc: [0x6cbf84, 0xd9a84e, 0xe06c6c, 0xe08a4e, 0x7c9fc9, 0x8fb3b0],
        lanes: [
            0x7c9fc9, 0xa98bc4, 0x6cbf84, 0xe08a4e, 0xe06c6c, 0x5fb3b3, 0xd9a84e, 0xc47fa6,
        ],
    }
    .palette()
}

/// Graphite, light.
fn graphite_light() -> ThemePalette {
    Spec {
        background: 0xe9eaec,
        surface: 0xf3f4f5,
        panel: 0xfbfbfc,
        elevated: 0xffffff,
        border: rgb(0xcfd1d5),
        border_variant: 0xe1e3e6,
        text: [0x1d1f23, 0x565a62, 0x6c7078, 0x9a9ea6],
        accent: 0x3b6ea8,
        status: [0xc23b3b, 0x9a6a00, 0x2e7d4a, 0x3b6ea8],
        vc: [0x2e7d4a, 0x9a6a00, 0xc23b3b, 0xb45309, 0x3b6ea8, 0x3d7a78],
        lanes: [
            0x3b6ea8, 0x7a4fa8, 0x2e7d4a, 0xb45309, 0xc23b3b, 0x2c7a7a, 0x9a6a00, 0xa8437a,
        ],
    }
    .palette()
}

/// High Contrast Dark: pure black ground, white text, saturated accents, and
/// state overlays twice as strong as other themes'.
fn high_contrast_dark() -> ThemePalette {
    ThemePalette {
        state_strength: 2.0,
        ..Spec {
            background: 0x000000,
            surface: 0x0a0a0a,
            panel: 0x050505,
            elevated: 0x141414,
            border: rgb(0x595959),
            border_variant: 0x333333,
            text: [0xffffff, 0xcccccc, 0xa3a3a3, 0x595959],
            accent: 0x00ffff,
            status: [0xff1a1a, 0xffff00, 0x00ff00, 0x1a8cff],
            vc: [0x00ff00, 0xffff00, 0xff1a1a, 0xff8c1a, 0x1a8cff, 0x2ee5e5],
            lanes: [
                0x00ffff, 0xff66ff, 0x00ff00, 0xff8c1a, 0xff1a1a, 0x1a8cff, 0xffff00, 0xffffff,
            ],
        }
        .palette()
    }
}

/// High Contrast Light: white ground, black text, deep saturated accents.
fn high_contrast_light() -> ThemePalette {
    ThemePalette {
        state_strength: 2.0,
        ..Spec {
            background: 0xf0f0f0,
            surface: 0xffffff,
            panel: 0xffffff,
            elevated: 0xffffff,
            border: rgb(0x6e6e6e),
            border_variant: 0xb3b3b3,
            text: [0x000000, 0x2e2e2e, 0x4d4d4d, 0x767676],
            accent: 0x0040c0,
            status: [0xc00000, 0x7a5c00, 0x006600, 0x0040c0],
            vc: [0x006600, 0x7a5c00, 0xc00000, 0xa63c00, 0x0040c0, 0x006b6b],
            lanes: [
                0x0040c0, 0x7a00a8, 0x006600, 0xa63c00, 0xc00000, 0x006b6b, 0x7a5c00, 0xa8005a,
            ],
        }
        .palette()
    }
}

/// Every built-in theme's name, appearance and palette, in the order the
/// picker lists them.
fn builtin_palettes() -> Vec<(&'static str, Appearance, ThemePalette)> {
    use Appearance::{Dark, Light};
    vec![
        (DEFAULT_DARK_THEME, Dark, catppuccin_mocha()),
        ("Catppuccin Macchiato", Dark, catppuccin_macchiato()),
        ("Catppuccin Frappé", Dark, catppuccin_frappe()),
        (DEFAULT_LIGHT_THEME, Light, catppuccin_latte()),
        ("Tokyo Night", Dark, tokyo_night()),
        ("Nord", Dark, nord()),
        ("Dracula", Dark, dracula()),
        ("One Dark", Dark, one_dark()),
        ("One Light", Light, one_light()),
        ("GitHub Dark", Dark, github_dark()),
        ("GitHub Light", Light, github_light()),
        ("Gruvbox Dark", Dark, gruvbox_dark()),
        ("Gruvbox Light", Light, gruvbox_light()),
        ("Solarized Dark", Dark, solarized_dark()),
        ("Solarized Light", Light, solarized_light()),
        ("Rosé Pine", Dark, rose_pine()),
        ("Rosé Pine Dawn", Light, rose_pine_dawn()),
        ("Everforest Dark", Dark, everforest_dark()),
        ("Ayu Mirage", Dark, ayu_mirage()),
        ("Graphite Dark", Dark, graphite_dark()),
        ("Graphite Light", Light, graphite_light()),
        ("Cream & Blue", Light, cream_blue()),
        ("High Contrast Dark", Dark, high_contrast_dark()),
        ("High Contrast Light", Light, high_contrast_light()),
    ]
}

/// All built-in themes, the default first.
///
/// They are defined in Rust so they are always available and cannot drift from
/// on-disk assets. JSON is used only for user themes in the config directory.
pub fn builtin_themes() -> Vec<Arc<Theme>> {
    builtin_palettes()
        .into_iter()
        .map(|(name, appearance, palette)| {
            Arc::new(Theme::from_palette(name, appearance, &palette))
        })
        .collect()
}

/// The built-in theme called `name`, as shipped: what "Reset to built-in"
/// restores after a user theme has replaced it.
pub fn builtin_theme(name: &str) -> Option<Theme> {
    builtin_palettes()
        .into_iter()
        .find(|(builtin, _, _)| *builtin == name)
        .map(|(name, appearance, palette)| Theme::from_palette(name, appearance, &palette))
}

/// Whether `name` is one of the built-in themes.
pub fn is_builtin_theme(name: &str) -> bool {
    builtin_palettes()
        .iter()
        .any(|(builtin, _, _)| *builtin == name)
}
