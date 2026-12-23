//! A theme is designed from a small palette; every colour the interface draws
//! with is derived from it here.
//!
//! The palette names the colours a theme author chooses: the background
//! layers, the borders, four text levels, an accent, the status and
//! version-control colours and the graph's lane colours. [`derive`] turns it
//! into the full [`ThemeColors`] and [`StatusColors`]:
//!
//! - hover, active and selected states are overlays of the text colour at
//!   fixed alphas, so they read on every surface they are drawn on instead of
//!   repeating one surface's own colour;
//! - every colour that is read as text or found as an indicator is held to a
//!   contrast floor against the surfaces it sits on, lifted (on dark themes) or
//!   deepened (on light ones) just far enough to meet it.

use gpui::Hsla;
use serde::{Deserialize, Serialize};

use crate::colors::{StatusColors, ThemeColors};
use crate::contrast::{
    contrast_ratio, MIN_INDICATOR_CONTRAST, MIN_SECONDARY_TEXT_CONTRAST, MIN_TEXT_CONTRAST,
};
use crate::theme::Appearance;

/// How many lane colours the commit graph cycles through.
pub const LANE_COUNT: usize = 8;

/// Alpha of the text-colour overlay under the pointer.
const HOVER_ALPHA: f32 = 0.06;
/// Alpha of the text-colour overlay while pressed.
const ACTIVE_ALPHA: f32 = 0.10;
/// Alpha of the text-colour overlay on a selected row or toggled control.
const SELECTED_ALPHA: f32 = 0.14;
/// Alpha of a filled control's resting fill.
const FILL_ALPHA: f32 = 0.10;
/// Alpha of a disabled filled control: present, but plainly below a live one.
const DISABLED_FILL_ALPHA: f32 = 0.05;
/// The least contrast each state keeps against every surface. A theme whose
/// text sits close to its surfaces (a soft light theme) gets stronger
/// overlays than the alphas above, so its states still show.
const MIN_HOVER_CONTRAST: f32 = 1.10;
const MIN_ACTIVE_CONTRAST: f32 = 1.15;
const MIN_SELECTED_CONTRAST: f32 = 1.20;
const MIN_FILL_CONTRAST: f32 = 1.15;
const MIN_DISABLED_FILL_CONTRAST: f32 = 1.09;
/// The least contrast between a live fill and a disabled one.
const MIN_FILL_STEP_CONTRAST: f32 = 1.10;
/// The least contrast of a border against every surface, and of a quieter
/// in-panel divider against the panels.
const MIN_BORDER_CONTRAST: f32 = 1.20;
const MIN_BORDER_VARIANT_CONTRAST: f32 = 1.10;
/// Alpha of a scrollbar thumb, and of one under the pointer.
const THUMB_ALPHA: f32 = 0.20;
const THUMB_HOVER_ALPHA: f32 = 0.32;
/// How far an accent fill moves towards its label colour under the pointer
/// and while pressed.
const ACCENT_HOVER_MIX: f32 = 0.12;
const ACCENT_ACTIVE_MIX: f32 = 0.22;
/// Minimum contrast for disabled labels: findable, plainly "off".
const MIN_DISABLED_TEXT_CONTRAST: f32 = 2.0;

/// The colours a theme is designed from.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ThemePalette {
    /// The window's ground, behind every panel.
    pub background: Hsla,
    /// Title, tab and status bars, and side panels.
    pub surface: Hsla,
    /// The main content panels: the graph, the diff, the editor.
    pub panel: Hsla,
    /// Popovers, menus and dialogs.
    pub elevated: Hsla,
    pub border: Hsla,
    /// Quieter dividers inside a panel.
    pub border_variant: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_placeholder: Hsla,
    pub text_disabled: Hsla,
    /// The one colour that marks focus, selection and the primary action.
    pub accent: Hsla,
    pub error: Hsla,
    pub warning: Hsla,
    pub success: Hsla,
    pub info: Hsla,
    pub added: Hsla,
    pub modified: Hsla,
    pub deleted: Hsla,
    pub conflict: Hsla,
    pub renamed: Hsla,
    pub untracked: Hsla,
    pub lanes: [Hsla; LANE_COUNT],
    /// Scales the state overlays: 1.0 for ordinary themes, higher for
    /// high-contrast ones that want hover and selection to stand out more.
    pub state_strength: f32,
}

impl ThemePalette {
    /// The palette a full set of colours was derived from, or the closest one
    /// for colours written by hand (a user theme file).
    pub fn from_colors(colors: &ThemeColors, status: &StatusColors) -> Self {
        Self {
            background: colors.background,
            surface: colors.surface_background,
            panel: colors.panel_background,
            elevated: colors.elevated_surface_background,
            border: colors.border,
            border_variant: colors.border_variant,
            text: colors.text,
            text_muted: colors.text_muted,
            text_placeholder: colors.text_placeholder,
            text_disabled: colors.text_disabled,
            accent: colors.accent,
            error: status.error,
            warning: status.warning,
            success: status.success,
            info: status.info,
            added: colors.vc_added,
            modified: colors.vc_modified,
            deleted: colors.vc_deleted,
            conflict: colors.vc_conflict,
            renamed: colors.vc_renamed,
            untracked: colors.vc_untracked,
            lanes: colors.lanes,
            state_strength: 1.0,
        }
    }

    /// The surfaces text and indicators are drawn on.
    fn grounds(&self) -> [Hsla; 4] {
        [self.background, self.surface, self.panel, self.elevated]
    }
}

/// `color` with its alpha replaced.
fn with_alpha(color: Hsla, a: f32) -> Hsla {
    Hsla { a, ..color }
}

/// `over` composited at `amount` onto opaque `base`.
fn mix(base: Hsla, over: Hsla, amount: f32) -> Hsla {
    base.blend(with_alpha(over, amount))
}

/// `color`, lightened (`lighten`) or darkened just far enough that it reaches
/// `min` contrast against every one of `grounds`. Returned unchanged when it
/// already does; stops at white or black when it cannot.
pub fn ensure_contrast(color: Hsla, grounds: &[Hsla], min: f32, lighten: bool) -> Hsla {
    ensure_by(color, lighten, |c| {
        grounds.iter().all(|g| contrast_ratio(c, *g) >= min)
    })
}

/// `color`, lightened or darkened in small steps until `passes` holds, or
/// until it reaches white or black.
fn ensure_by(color: Hsla, lighten: bool, passes: impl Fn(Hsla) -> bool) -> Hsla {
    let step = if lighten { 0.005 } else { -0.005 };
    let mut out = color;
    while !passes(out) {
        let l = out.l + step;
        if !(0.0..=1.0).contains(&l) {
            out.l = l.clamp(0.0, 1.0);
            break;
        }
        out.l = l;
    }
    out
}

/// The smallest alpha from `start` up at which `text` overlaid on each of
/// `grounds` satisfies `ok`.
fn alpha_reaching(
    text: Hsla,
    grounds: &[Hsla],
    start: f32,
    ok: impl Fn(Hsla, Hsla) -> bool,
) -> f32 {
    let mut alpha = start.clamp(0.0, 1.0);
    while alpha < 1.0 && !grounds.iter().all(|g| ok(with_alpha(text, alpha), *g)) {
        alpha = (alpha + 0.005).min(1.0);
    }
    alpha
}

/// The smallest alpha from `start` up at which `text` overlaid on each of
/// `grounds` reaches `min` contrast with it.
fn overlay_alpha(text: Hsla, grounds: &[Hsla], start: f32, min: f32) -> f32 {
    alpha_reaching(text, grounds, start, |overlay, ground| {
        contrast_ratio(overlay, ground) >= min
    })
}

/// The label colour for text on an `accent` fill: whichever of the theme's
/// darkest colour and white reads better on it, or black for a mid-tone
/// accent on which neither reaches body-text contrast.
fn on_accent(accent: Hsla, darkest: Hsla) -> Hsla {
    let white = gpui::white();
    let best = if contrast_ratio(white, accent) >= contrast_ratio(darkest, accent) {
        white
    } else {
        darkest
    };
    let black = gpui::black();
    if contrast_ratio(best, accent) < MIN_TEXT_CONTRAST
        && contrast_ratio(black, accent) > contrast_ratio(best, accent)
    {
        black
    } else {
        best
    }
}

/// The darker of two colours by luminance.
fn darker(a: Hsla, b: Hsla) -> Hsla {
    if crate::contrast::relative_luminance(a) <= crate::contrast::relative_luminance(b) {
        a
    } else {
        b
    }
}

/// What coloured text is drawn on.
struct TextGrounds {
    /// Where most of it sits: the side panels and the main content.
    panels: [Hsla; 2],
    /// Every surface, plain and with a selected row's overlay.
    all: [Hsla; 8],
}

impl TextGrounds {
    fn new(background: Hsla, surface: Hsla, panel: Hsla, elevated: Hsla, selected: Hsla) -> Self {
        let plain = [background, surface, panel, elevated];
        Self {
            panels: [surface, panel],
            all: std::array::from_fn(|i| match plain.get(i) {
                Some(ground) => *ground,
                None => plain[i - plain.len()].blend(selected),
            }),
        }
    }

    /// `color` as text: body-text contrast in the panels, and enough to be
    /// read on a selected row and on the other surfaces.
    fn readable(&self, color: Hsla, lighten: bool) -> Hsla {
        ensure_by(color, lighten, |color| {
            let reaches = |min: f32| move |ground: &Hsla| contrast_ratio(color, *ground) >= min;
            self.panels.iter().all(reaches(MIN_TEXT_CONTRAST))
                && self.all.iter().all(reaches(MIN_SECONDARY_TEXT_CONTRAST))
        })
    }
}

/// Alpha of the tint a chip lays under text of the same colour.
pub const CHIP_TINT_ALPHA: f32 = 0.15;
/// Alpha of the tint behind the line number and sign of a changed line, the
/// strongest one the diff lays under muted text.
const DIFF_GUTTER_ALPHA: f32 = 0.20;

/// `color` as text on a tint of itself (see [`CHIP_TINT_ALPHA`]) over the
/// panels of a theme: moved just far enough from the tint to be read.
pub fn text_on_own_tint(color: Hsla, colors: &ThemeColors) -> Hsla {
    let grounds = [colors.surface_background, colors.panel_background]
        .map(|ground| mix(ground, color, CHIP_TINT_ALPHA));
    let lighten = crate::contrast::relative_luminance(colors.panel_background) < 0.18;
    ensure_contrast(color, &grounds, MIN_TEXT_CONTRAST, lighten)
}

/// The accent tokens for `accent` on a theme whose text sits on `grounds`.
struct AccentTokens {
    pub fill: Hsla,
    pub hover: Hsla,
    pub active: Hsla,
    pub on_accent: Hsla,
    /// The accent as text and as a focus ring.
    pub foreground: Hsla,
}

fn accent_tokens(
    accent: Hsla,
    grounds: &TextGrounds,
    darkest: Hsla,
    lighten: bool,
) -> AccentTokens {
    let label = on_accent(accent, darkest);
    // Hover and press move the fill away from its label, so the label only
    // gains contrast; an accent already at the far end (a near-white cyan
    // under a dark label) moves towards the label instead, which still
    // leaves it far above the floor.
    let away = if crate::contrast::relative_luminance(label) > 0.5 {
        gpui::black()
    } else {
        gpui::white()
    };
    let towards = if contrast_ratio(mix(accent, away, ACCENT_HOVER_MIX), accent) >= 1.12 {
        away
    } else {
        label
    };
    AccentTokens {
        fill: accent,
        hover: mix(accent, towards, ACCENT_HOVER_MIX),
        active: mix(accent, towards, ACCENT_ACTIVE_MIX),
        on_accent: label,
        foreground: grounds.readable(accent, lighten),
    }
}

/// The alphas of the text-colour overlays for each state.
struct StateAlphas {
    hover: f32,
    active: f32,
    selected: f32,
    disabled_fill: f32,
    fill: f32,
}

impl StateAlphas {
    /// The weakest overlays of `text` that still show on every one of
    /// `grounds`, starting from the fixed alphas scaled by `strength`.
    fn for_text(text: Hsla, grounds: &[Hsla], strength: f32) -> Self {
        let alpha = |base: f32, min: f32| overlay_alpha(text, grounds, base * strength, min);
        let hover = alpha(HOVER_ALPHA, MIN_HOVER_CONTRAST);
        let active = alpha(ACTIVE_ALPHA, MIN_ACTIVE_CONTRAST).max(hover);
        let selected = alpha(SELECTED_ALPHA, MIN_SELECTED_CONTRAST).max(active);
        let disabled_fill = alpha(DISABLED_FILL_ALPHA, MIN_DISABLED_FILL_CONTRAST);
        let fill = alpha_reaching(
            text,
            grounds,
            (FILL_ALPHA * strength).max(disabled_fill),
            |overlay, ground| {
                contrast_ratio(overlay, ground) >= MIN_FILL_CONTRAST
                    && contrast_ratio(
                        ground.blend(overlay),
                        ground.blend(with_alpha(text, disabled_fill)),
                    ) >= MIN_FILL_STEP_CONTRAST
            },
        );
        Self {
            hover,
            active,
            selected,
            disabled_fill,
            fill,
        }
    }
}

/// Every colour of a theme, from its palette.
pub fn derive(palette: &ThemePalette, appearance: Appearance) -> (ThemeColors, StatusColors) {
    let p = palette;
    let lighten = appearance == Appearance::Dark;
    let grounds = p.grounds();
    let floor = |color: Hsla, min: f32| ensure_contrast(color, &grounds, min, lighten);
    let strength = p.state_strength.max(0.0);
    // Body text is also drawn on filled controls and code spans: a text
    // overlay on each surface. Lifting the text lifts that fill with it, so
    // both are measured with the candidate colour; and a soft theme whose
    // fill had to be strengthened to show measures its text again on the
    // stronger fill.
    let text_on_fill = |fill: f32| {
        ensure_by(p.text, lighten, |text| {
            grounds.iter().all(|ground| {
                let filled = ground.blend(with_alpha(text, fill));
                contrast_ratio(text, *ground) >= MIN_TEXT_CONTRAST
                    && contrast_ratio(text, filled) >= MIN_TEXT_CONTRAST
            })
        })
    };
    let mut assumed_fill = FILL_ALPHA * strength;
    let (text, states) = loop {
        let text = text_on_fill(assumed_fill);
        let states = StateAlphas::for_text(text, &grounds, strength);
        if states.fill <= assumed_fill + f32::EPSILON || assumed_fill >= 1.0 {
            break (text, states);
        }
        assumed_fill = states.fill;
    };
    let StateAlphas {
        hover,
        active,
        selected,
        disabled_fill,
        fill,
    } = states;
    let overlay = |alpha: f32| with_alpha(text, alpha.min(1.0));
    let border = ensure_contrast(p.border, &grounds, MIN_BORDER_CONTRAST, lighten);
    let border_variant = ensure_contrast(
        p.border_variant,
        &[p.surface, p.panel],
        MIN_BORDER_VARIANT_CONTRAST,
        lighten,
    );

    let text_grounds = TextGrounds::new(
        p.background,
        p.surface,
        p.panel,
        p.elevated,
        overlay(selected),
    );
    let readable = |color: Hsla| text_grounds.readable(color, lighten);
    let vc_added = readable(p.added);
    let vc_deleted = readable(p.deleted);
    // Muted text carries content too: authors, dates, descriptions, and the
    // line numbers on the tinted gutter of a changed line.
    let gutters = [vc_added, vc_deleted].map(|tint| mix(p.panel, tint, DIFF_GUTTER_ALPHA));
    let text_muted = ensure_by(readable(p.text_muted), lighten, |muted| {
        grounds
            .iter()
            .all(|ground| contrast_ratio(muted, *ground) >= MIN_TEXT_CONTRAST)
            && gutters
                .iter()
                .all(|gutter| contrast_ratio(muted, *gutter) >= MIN_SECONDARY_TEXT_CONTRAST)
    });
    let text_placeholder = floor(p.text_placeholder, MIN_SECONDARY_TEXT_CONTRAST);
    let text_disabled = ensure_contrast(
        p.text_disabled,
        &[p.surface, p.elevated],
        MIN_DISABLED_TEXT_CONTRAST,
        lighten,
    );
    let darkest = darker(p.background, p.text);
    let accent = accent_tokens(p.accent, &text_grounds, darkest, lighten);

    let lanes = p.lanes.map(|lane| {
        ensure_contrast(
            lane,
            &[p.background, p.surface, p.panel],
            MIN_INDICATOR_CONTRAST,
            lighten,
        )
    });
    let tint_alpha = if lighten { 0.15 } else { 0.10 };
    let hint_alpha = if lighten { 0.12 } else { 0.10 };
    let error = readable(p.error);
    let warning = readable(p.warning);
    let success = readable(p.success);
    let info = readable(p.info);

    let colors = ThemeColors {
        background: p.background,
        surface_background: p.surface,
        elevated_surface_background: p.elevated,
        editor_background: p.panel,

        border,
        border_variant,
        border_focused: accent.foreground,
        border_selected: accent.foreground,
        border_disabled: border_variant,
        border_transparent: gpui::transparent_black(),

        element_background: overlay(fill),
        element_hover: overlay(fill + hover),
        element_active: overlay(fill + active),
        element_selected: overlay(selected),
        element_disabled: overlay(disabled_fill),
        ghost_element_background: gpui::transparent_black(),
        ghost_element_hover: overlay(hover),
        ghost_element_active: overlay(active),
        ghost_element_selected: overlay(selected),

        text,
        text_muted,
        text_placeholder,
        text_disabled,
        text_accent: accent.foreground,

        icon: text,
        icon_muted: text_muted,
        icon_disabled: text_disabled,
        icon_accent: accent.foreground,

        accent: accent.fill,
        accent_hover: accent.hover,
        accent_active: accent.active,
        on_accent: accent.on_accent,

        title_bar_background: p.surface,
        toolbar_background: p.panel,
        tab_bar_background: p.surface,
        tab_active_background: p.panel,
        tab_inactive_background: p.surface,
        status_bar_background: p.surface,
        panel_background: p.panel,
        scrollbar_thumb_background: with_alpha(text, THUMB_ALPHA),
        scrollbar_thumb_hover_background: with_alpha(text, THUMB_HOVER_ALPHA),

        hint_background: with_alpha(info, hint_alpha),

        vc_added,
        vc_modified: readable(p.modified),
        vc_deleted,
        vc_conflict: readable(p.conflict),
        vc_renamed: readable(p.renamed),
        vc_untracked: readable(p.untracked),

        lanes,
    };

    let status = StatusColors {
        error,
        error_background: with_alpha(error, tint_alpha),
        warning,
        warning_background: with_alpha(warning, tint_alpha),
        success,
        success_background: with_alpha(success, tint_alpha),
        info,
        info_background: with_alpha(info, tint_alpha),
        hint: info,
    };

    (colors, status)
}

/// `colors` with their accent replaced by `accent`: the primary button, the
/// focus ring, selected labels and text selection all follow it.
pub fn apply_accent(colors: &mut ThemeColors, accent: Hsla, appearance: Appearance) {
    let grounds = TextGrounds::new(
        colors.background,
        colors.surface_background,
        colors.panel_background,
        colors.elevated_surface_background,
        colors.ghost_element_selected,
    );
    let darkest = darker(colors.background, colors.text);
    let tokens = accent_tokens(
        Hsla { a: 1.0, ..accent },
        &grounds,
        darkest,
        appearance == Appearance::Dark,
    );
    colors.accent = tokens.fill;
    colors.accent_hover = tokens.hover;
    colors.accent_active = tokens.active;
    colors.on_accent = tokens.on_accent;
    colors.text_accent = tokens.foreground;
    colors.icon_accent = tokens.foreground;
    colors.border_focused = tokens.foreground;
    colors.border_selected = tokens.foreground;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colors::rgb;

    #[test]
    fn a_colour_that_already_passes_is_left_alone() {
        let white = rgb(0xffffff);
        let black = rgb(0x000000);
        assert_eq!(ensure_contrast(white, &[black], 4.5, true), white);
    }

    #[test]
    fn a_faint_colour_is_lifted_to_the_floor_on_a_dark_ground() {
        let ground = rgb(0x1e1e2e);
        let faint = rgb(0x45475a);
        let lifted = ensure_contrast(faint, &[ground], 3.0, true);
        assert!(contrast_ratio(lifted, ground) >= 3.0);
        assert!(lifted.l > faint.l);
        // Only as far as needed: one step less would fail.
        let one_less = Hsla {
            l: lifted.l - 0.005,
            ..lifted
        };
        assert!(contrast_ratio(one_less, ground) < 3.0);
    }

    #[test]
    fn a_faint_colour_is_deepened_on_a_light_ground() {
        let ground = rgb(0xeff1f5);
        let faint = rgb(0xdf8e1d);
        let deepened = ensure_contrast(faint, &[ground], 3.0, false);
        assert!(contrast_ratio(deepened, ground) >= 3.0);
        assert!(deepened.l < faint.l);
    }

    #[test]
    fn the_accent_label_is_whichever_of_dark_and_white_reads_better() {
        let dark = rgb(0x11111b);
        assert_eq!(on_accent(rgb(0xcba6f7), dark), dark, "pastel accent");
        assert_eq!(on_accent(rgb(0x1e66f5), dark), gpui::white(), "deep accent");
    }

    #[test]
    fn states_are_overlays_of_the_text_colour() {
        let palette = crate::builtin::catppuccin_mocha();
        let (colors, _) = derive(&palette, Appearance::Dark);
        for state in [
            colors.ghost_element_hover,
            colors.ghost_element_active,
            colors.ghost_element_selected,
            colors.element_background,
            colors.element_disabled,
        ] {
            assert_eq!(
                (state.h, state.s, state.l),
                (colors.text.h, colors.text.s, colors.text.l)
            );
            assert!(state.a > 0.0 && state.a < 0.5);
        }
        assert!(colors.ghost_element_hover.a < colors.ghost_element_active.a);
        assert!(colors.ghost_element_active.a < colors.ghost_element_selected.a);
        assert!(colors.element_disabled.a < colors.element_background.a);
    }

    #[test]
    fn an_accent_override_moves_every_accent_token() {
        let palette = crate::builtin::catppuccin_mocha();
        let (mut colors, _) = derive(&palette, Appearance::Dark);
        let orange = rgb(0xfab387);
        apply_accent(&mut colors, orange, Appearance::Dark);
        assert_eq!(colors.accent, orange);
        assert_eq!(colors.border_focused, colors.text_accent);
        assert!(contrast_ratio(colors.on_accent, colors.accent) >= MIN_TEXT_CONTRAST);
        assert_ne!(colors.accent_hover, colors.accent);
    }

    #[test]
    fn a_palette_survives_a_round_trip_through_its_derived_colours() {
        let palette = crate::builtin::catppuccin_mocha();
        let (colors, status) = derive(&palette, Appearance::Dark);
        let again = ThemePalette::from_colors(&colors, &status);
        let (colors_again, _) = derive(&again, Appearance::Dark);
        assert_eq!(colors_again.element_background, colors.element_background);
        assert_eq!(colors_again.text_muted, colors.text_muted);
        assert_eq!(colors_again.lanes, colors.lanes);
    }
}
