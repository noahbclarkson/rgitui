//! WCAG contrast arithmetic for theme colours.
//!
//! Used by the theme tests to hold every built-in theme to the same legibility
//! floor, and available to the theme editor to warn about a custom colour that
//! falls below it.

use gpui::{Hsla, Rgba};

/// Minimum contrast for body text (WCAG AA, normal text).
pub const MIN_TEXT_CONTRAST: f32 = 4.5;
/// Minimum contrast for text in passing: placeholders, and coloured or muted
/// text for as long as the row it is on is selected.
pub const MIN_SECONDARY_TEXT_CONTRAST: f32 = 3.0;
/// Minimum contrast for a non-text indicator the user must be able to find,
/// such as a focus ring (WCAG 2.2 "focus appearance", 3:1).
pub const MIN_INDICATOR_CONTRAST: f32 = 3.0;

fn linear_channel(c: f32) -> f32 {
    if c <= 0.039_28 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Relative luminance of an opaque colour, as defined by WCAG 2.x.
pub fn relative_luminance(color: Hsla) -> f32 {
    let rgba = Rgba::from(color);
    0.2126 * linear_channel(rgba.r)
        + 0.7152 * linear_channel(rgba.g)
        + 0.0722 * linear_channel(rgba.b)
}

/// Contrast ratio between `foreground` drawn over `background`.
///
/// A translucent foreground is composited onto the background first, which is
/// how it is actually painted. The background is assumed opaque.
pub fn contrast_ratio(foreground: Hsla, background: Hsla) -> f32 {
    let background = Hsla {
        a: 1.0,
        ..background
    };
    let foreground = background.blend(foreground);
    let a = relative_luminance(foreground);
    let b = relative_luminance(background);
    let (light, dark) = if a > b { (a, b) } else { (b, a) };
    (light + 0.05) / (dark + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{builtin_themes, Theme};

    fn rgb(hex: u32) -> Hsla {
        crate::rgba_u8_to_hsla((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 255)
    }

    #[test]
    fn black_on_white_is_twenty_one_to_one() {
        let ratio = contrast_ratio(rgb(0x000000), rgb(0xffffff));
        assert!((ratio - 21.0).abs() < 0.01, "{ratio}");
    }

    #[test]
    fn contrast_is_symmetric_for_opaque_colours() {
        let a = rgb(0x336699);
        let b = rgb(0xeeeeee);
        assert!((contrast_ratio(a, b) - contrast_ratio(b, a)).abs() < 0.001);
    }

    #[test]
    fn a_transparent_foreground_has_no_contrast() {
        let clear = Hsla {
            a: 0.0,
            ..rgb(0x000000)
        };
        assert!((contrast_ratio(clear, rgb(0xffffff)) - 1.0).abs() < 0.001);
    }

    /// The surfaces text is drawn on, by name, for the failure message.
    fn text_surfaces(theme: &Theme) -> [(&'static str, Hsla); 4] {
        let c = &theme.colors;
        [
            ("background", c.background),
            ("surface_background", c.surface_background),
            ("panel_background", c.panel_background),
            ("elevated_surface_background", c.elevated_surface_background),
        ]
    }

    fn failures(min: f32, check: impl Fn(&Theme) -> Vec<(String, f32)>) -> Vec<String> {
        builtin_themes()
            .iter()
            .flat_map(|theme| {
                check(theme)
                    .into_iter()
                    .filter(|(_, ratio)| *ratio < min)
                    .map(|(what, ratio)| format!("{}: {what} = {ratio:.2}", theme.name))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn body_text_is_legible_on_every_surface_of_every_builtin_theme() {
        let bad = failures(MIN_TEXT_CONTRAST, |theme| {
            text_surfaces(theme)
                .into_iter()
                .map(|(name, bg)| {
                    (
                        format!("text on {name}"),
                        contrast_ratio(theme.colors.text, bg),
                    )
                })
                .collect()
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn muted_text_is_legible_on_every_surface_of_every_builtin_theme() {
        let bad = failures(MIN_TEXT_CONTRAST, |theme| {
            text_surfaces(theme)
                .into_iter()
                .map(|(name, bg)| {
                    (
                        format!("text_muted on {name}"),
                        contrast_ratio(theme.colors.text_muted, bg),
                    )
                })
                .collect()
        });
        assert!(bad.is_empty(), "{bad:#?}");
        for theme in builtin_themes() {
            let c = &theme.colors;
            assert!(
                contrast_ratio(c.text_muted, c.panel_background)
                    < contrast_ratio(c.text, c.panel_background),
                "{}: muted text is not quieter than body text",
                theme.name
            );
        }
    }

    #[test]
    fn placeholders_stay_readable_in_every_builtin_theme() {
        let bad = failures(MIN_SECONDARY_TEXT_CONTRAST, |theme| {
            let c = &theme.colors;
            let mut out = Vec::new();
            for (name, bg) in text_surfaces(theme) {
                out.push((
                    format!("text_placeholder on {name}"),
                    contrast_ratio(c.text_placeholder, bg),
                ));
                out.push((
                    format!("icon_muted on {name}"),
                    contrast_ratio(c.icon_muted, bg),
                ));
            }
            out.push((
                "text_placeholder on editor_background".into(),
                contrast_ratio(c.text_placeholder, c.editor_background),
            ));
            out
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn disabled_text_is_dimmer_than_muted_text_but_still_visible() {
        // Disabled labels say what is unavailable; they must read as "off",
        // not vanish. 2:1 keeps them findable while clearly below muted text.
        let bad = failures(2.0, |theme| {
            let c = &theme.colors;
            vec![
                (
                    "text_disabled on surface_background".into(),
                    contrast_ratio(c.text_disabled, c.surface_background),
                ),
                (
                    "text_disabled on elevated_surface_background".into(),
                    contrast_ratio(c.text_disabled, c.elevated_surface_background),
                ),
            ]
        });
        assert!(bad.is_empty(), "{bad:#?}");
        for theme in builtin_themes() {
            let c = &theme.colors;
            assert!(
                contrast_ratio(c.text_disabled, c.surface_background)
                    < contrast_ratio(c.text_muted, c.surface_background),
                "{}: disabled text is not dimmer than muted text",
                theme.name
            );
        }
    }

    #[test]
    fn focus_ring_is_visible_against_every_surface_of_every_builtin_theme() {
        let bad = failures(MIN_INDICATOR_CONTRAST, |theme| {
            text_surfaces(theme)
                .into_iter()
                .map(|(name, bg)| {
                    (
                        format!("border_focused on {name}"),
                        contrast_ratio(theme.colors.border_focused, bg),
                    )
                })
                .collect()
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// The least contrast an overlay or fill needs against the surface under
    /// it to be seen at all. Hover is the faintest state by design.
    const MIN_STATE_CONTRAST: f32 = 1.08;

    #[test]
    fn hover_selected_disabled_and_filled_states_show_on_every_surface_of_every_builtin_theme() {
        let bad = failures(MIN_STATE_CONTRAST, |theme| {
            let c = &theme.colors;
            let mut out = Vec::new();
            for (surface, bg) in text_surfaces(theme) {
                for (name, color) in [
                    ("ghost_element_hover", c.ghost_element_hover),
                    ("ghost_element_active", c.ghost_element_active),
                    ("ghost_element_selected", c.ghost_element_selected),
                    ("element_background", c.element_background),
                    ("element_hover", c.element_hover),
                    ("element_selected", c.element_selected),
                    ("element_disabled", c.element_disabled),
                ] {
                    out.push((format!("{name} on {surface}"), contrast_ratio(color, bg)));
                }
            }
            out
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn labels_on_filled_controls_stay_legible_in_every_builtin_theme() {
        let bad = failures(MIN_TEXT_CONTRAST, |theme| {
            let c = &theme.colors;
            text_surfaces(theme)
                .into_iter()
                .map(|(surface, bg)| {
                    (
                        format!("text on element_background over {surface}"),
                        contrast_ratio(c.text, bg.blend(c.element_background)),
                    )
                })
                .collect()
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn a_disabled_fill_reads_differently_from_an_enabled_one() {
        let bad = failures(MIN_STATE_CONTRAST, |theme| {
            let c = &theme.colors;
            text_surfaces(theme)
                .into_iter()
                .map(|(surface, bg)| {
                    let enabled = bg.blend(c.element_background);
                    let disabled = bg.blend(c.element_disabled);
                    (
                        format!("element_background vs element_disabled on {surface}"),
                        contrast_ratio(enabled, disabled),
                    )
                })
                .collect()
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn dividers_show_on_every_surface_of_every_builtin_theme() {
        // Popover and dialog dividers use `border`; dividers inside a panel
        // use `border_variant`, which only has to show on the panels.
        let bad = failures(MIN_STATE_CONTRAST, |theme| {
            let c = &theme.colors;
            let mut out: Vec<(String, f32)> = text_surfaces(theme)
                .into_iter()
                .map(|(surface, bg)| (format!("border on {surface}"), contrast_ratio(c.border, bg)))
                .collect();
            for (surface, bg) in [
                ("surface_background", c.surface_background),
                ("panel_background", c.panel_background),
            ] {
                out.push((
                    format!("border_variant on {surface}"),
                    contrast_ratio(c.border_variant, bg),
                ));
            }
            out
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn primary_buttons_are_legible_and_their_states_differ_in_every_builtin_theme() {
        let bad = failures(MIN_TEXT_CONTRAST, |theme| {
            let c = &theme.colors;
            vec![
                (
                    "on_accent on accent".into(),
                    contrast_ratio(c.on_accent, c.accent),
                ),
                (
                    "on_accent on accent_hover".into(),
                    contrast_ratio(c.on_accent, c.accent_hover),
                ),
            ]
        });
        assert!(bad.is_empty(), "{bad:#?}");
        let same = failures(MIN_STATE_CONTRAST, |theme| {
            let c = &theme.colors;
            vec![(
                "accent vs accent_hover".into(),
                contrast_ratio(c.accent, c.accent_hover),
            )]
        });
        assert!(same.is_empty(), "{same:#?}");
    }

    #[test]
    fn graph_lanes_are_visible_on_the_graph_in_every_builtin_theme() {
        let bad = failures(MIN_INDICATOR_CONTRAST, |theme| {
            let c = &theme.colors;
            let mut out = Vec::new();
            for (i, lane) in c.lanes.iter().enumerate() {
                for (surface, bg) in [
                    ("panel_background", c.panel_background),
                    ("surface_background", c.surface_background),
                ] {
                    out.push((format!("lane {i} on {surface}"), contrast_ratio(*lane, bg)));
                }
            }
            out
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// The colours file names, ref labels, links and messages are drawn in.
    fn coloured_text(theme: &Theme) -> [(&'static str, Hsla); 11] {
        let s = &theme.status;
        let c = &theme.colors;
        [
            ("error", s.error),
            ("warning", s.warning),
            ("success", s.success),
            ("info", s.info),
            ("vc_added", c.vc_added),
            ("vc_modified", c.vc_modified),
            ("vc_deleted", c.vc_deleted),
            ("vc_conflict", c.vc_conflict),
            ("vc_renamed", c.vc_renamed),
            ("vc_untracked", c.vc_untracked),
            ("text_accent", c.text_accent),
        ]
    }

    #[test]
    fn coloured_text_is_legible_in_the_panels_of_every_builtin_theme() {
        let bad = failures(MIN_TEXT_CONTRAST, |theme| {
            let c = &theme.colors;
            let mut out = Vec::new();
            for (surface, bg) in [
                ("surface_background", c.surface_background),
                ("panel_background", c.panel_background),
            ] {
                for (name, color) in coloured_text(theme) {
                    out.push((format!("{name} on {surface}"), contrast_ratio(color, bg)));
                    let tinted = bg.blend(Hsla {
                        a: crate::palette::CHIP_TINT_ALPHA,
                        ..color
                    });
                    let label = crate::palette::text_on_own_tint(color, c);
                    out.push((
                        format!("{name} chip on {surface}"),
                        contrast_ratio(label, tinted),
                    ));
                }
            }
            out
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn muted_and_coloured_text_can_be_read_on_a_selected_row_of_every_builtin_theme() {
        let bad = failures(MIN_SECONDARY_TEXT_CONTRAST, |theme| {
            let c = &theme.colors;
            let mut out = Vec::new();
            for (surface, bg) in text_surfaces(theme) {
                let selected = bg.blend(c.ghost_element_selected);
                for (name, color) in coloured_text(theme)
                    .into_iter()
                    .chain([("text_muted", c.text_muted)])
                {
                    out.push((
                        format!("{name} selected on {surface}"),
                        contrast_ratio(color, selected),
                    ));
                }
            }
            out
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn signs_and_line_numbers_show_on_the_diff_gutter_of_every_builtin_theme() {
        // As `rgitui_diff` tints it: 20% of the change's colour.
        let bad = failures(MIN_SECONDARY_TEXT_CONTRAST, |theme| {
            let c = &theme.colors;
            [("added", c.vc_added), ("deleted", c.vc_deleted)]
                .into_iter()
                .flat_map(|(kind, color)| {
                    let gutter = c.panel_background.blend(Hsla { a: 0.20, ..color });
                    [
                        (format!("{kind} sign"), contrast_ratio(color, gutter)),
                        (
                            format!("line number on {kind}"),
                            contrast_ratio(c.text_muted, gutter),
                        ),
                    ]
                })
                .collect()
        });
        assert!(bad.is_empty(), "{bad:#?}");
    }
}
