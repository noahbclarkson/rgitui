use std::sync::Arc;

use gpui::{
    point, px, App, BorrowAppContext, BoxShadow, Global, Hsla, Styled, Window, WindowAppearance,
};
use rgitui_settings::{AppSettings, AppearanceMode, SettingsState};
use serde::Serialize;

use crate::builtin::{builtin_themes, DEFAULT_DARK_THEME, DEFAULT_LIGHT_THEME};
use crate::colors::{hex_to_hsla_strict, StatusColors, ThemeColors};
use crate::palette::{apply_accent, derive, ThemePalette};
use crate::typography::{Radius, Typography};

/// Visual appearance mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    Light,
    Dark,
}

impl From<WindowAppearance> for Appearance {
    fn from(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Appearance::Light,
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Appearance::Dark,
        }
    }
}

/// A complete theme definition.
#[derive(Debug, Clone, Serialize)]
pub struct Theme {
    pub name: String,
    pub appearance: Appearance,
    pub colors: ThemeColors,
    pub status: StatusColors,
}

impl Theme {
    /// The theme designed from `palette`.
    pub fn from_palette(
        name: impl Into<String>,
        appearance: Appearance,
        palette: &ThemePalette,
    ) -> Self {
        let (colors, status) = derive(palette, appearance);
        Self {
            name: name.into(),
            appearance,
            colors,
            status,
        }
    }

    /// The palette this theme's colours come from.
    pub fn palette(&self) -> ThemePalette {
        ThemePalette::from_colors(&self.colors, &self.status)
    }

    /// The colour of commit-graph lane `index` in this theme.
    pub fn lane_color(&self, index: usize) -> Hsla {
        self.colors.lane(index)
    }
}

/// What the settings ask the theme to be. Compared with the last applied
/// choice so an unrelated settings change does no theme work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeChoice {
    pub mode: AppearanceMode,
    /// The theme last picked, whatever its appearance; read when the slot
    /// for an appearance is empty (settings from before per-appearance
    /// themes).
    pub theme: String,
    pub light_theme: String,
    pub dark_theme: String,
    pub accent_color: String,
}

impl ThemeChoice {
    pub fn from_settings(settings: &AppSettings) -> Self {
        Self {
            mode: settings.appearance_mode,
            theme: settings.theme.clone(),
            light_theme: settings.light_theme.clone(),
            dark_theme: settings.dark_theme.clone(),
            accent_color: settings.accent_color.clone(),
        }
    }

    /// The appearance shown when the system is `system`.
    pub fn appearance(&self, system: Appearance) -> Appearance {
        match self.mode {
            AppearanceMode::Auto => system,
            AppearanceMode::Light => Appearance::Light,
            AppearanceMode::Dark => Appearance::Dark,
        }
    }

    /// The accent override, if one is set and parses.
    pub fn accent(&self) -> Option<Hsla> {
        let hex = self.accent_color.trim();
        if hex.is_empty() {
            None
        } else {
            hex_to_hsla_strict(hex)
        }
    }
}

/// The name of the theme to show for `choice` while the system appearance is
/// `system`, among `available`.
///
/// The slot for the wanted appearance wins when it names an available theme;
/// otherwise the last picked theme, if it has that appearance; otherwise the
/// default for that appearance.
pub fn resolve_theme_name(
    choice: &ThemeChoice,
    system: Appearance,
    available: &[Arc<Theme>],
) -> String {
    let wanted = choice.appearance(system);
    let slot = match wanted {
        Appearance::Light => &choice.light_theme,
        Appearance::Dark => &choice.dark_theme,
    };
    let exists = |name: &str| available.iter().any(|t| t.name == name);
    if !slot.is_empty() && exists(slot) {
        return slot.clone();
    }
    if available
        .iter()
        .any(|t| t.name == choice.theme && t.appearance == wanted)
    {
        return choice.theme.clone();
    }
    match wanted {
        Appearance::Light => DEFAULT_LIGHT_THEME.to_string(),
        Appearance::Dark => DEFAULT_DARK_THEME.to_string(),
    }
}

/// Global theme state stored in GPUI's global system.
pub struct ThemeState {
    active: Arc<Theme>,
    available: Vec<Arc<Theme>>,
    /// The appearance the system reported last.
    system: Appearance,
    /// The theme and accent the active theme was last built from, so a
    /// settings change that touches neither does nothing.
    applied: Option<(Arc<Theme>, Option<Hsla>)>,
}

impl Global for ThemeState {}

fn upsert_theme_by_name(available: &mut Vec<Arc<Theme>>, theme: Arc<Theme>) {
    if let Some(existing) = available.iter_mut().find(|t| t.name == theme.name) {
        *existing = theme;
    } else {
        available.push(theme);
    }
}

impl ThemeState {
    pub fn theme(&self) -> &Arc<Theme> {
        &self.active
    }

    pub fn appearance(&self) -> Appearance {
        self.active.appearance
    }

    pub fn available_themes(&self) -> &[Arc<Theme>] {
        &self.available
    }

    /// Set the active theme directly, without adding it to the list: a
    /// preview, such as the theme editor's live edits.
    pub fn set_active_theme(&mut self, theme: Arc<Theme>) {
        self.active = theme;
        self.applied = None;
    }

    /// Add or replace themes in the list without changing the active one.
    pub fn add_themes(&mut self, themes: impl IntoIterator<Item = Arc<Theme>>) {
        for theme in themes {
            upsert_theme_by_name(&mut self.available, theme);
        }
        self.applied = None;
    }

    /// Remove a user theme. A built-in of the same name that the user theme
    /// replaced is restored in its place.
    pub fn remove_theme(&mut self, name: &str) {
        match crate::builtin::builtin_theme(name) {
            Some(builtin) => upsert_theme_by_name(&mut self.available, Arc::new(builtin)),
            None => self.available.retain(|theme| theme.name != name),
        }
        self.applied = None;
    }

    /// Show the theme `choice` asks for. Returns whether the active theme
    /// changed.
    fn apply_choice(&mut self, choice: &ThemeChoice) -> bool {
        let name = resolve_theme_name(choice, self.system, &self.available);
        let Some(base) = self
            .available
            .iter()
            .find(|theme| theme.name == name)
            .or_else(|| self.available.first())
            .cloned()
        else {
            return false;
        };
        let accent = choice.accent();
        if let Some((applied, applied_accent)) = &self.applied {
            if Arc::ptr_eq(applied, &base) && *applied_accent == accent {
                return false;
            }
        }
        self.active = match accent {
            Some(accent) => {
                let mut theme = (*base).clone();
                apply_accent(&mut theme.colors, accent, theme.appearance);
                Arc::new(theme)
            }
            None => base.clone(),
        };
        self.applied = Some((base, accent));
        true
    }
}

/// Convenience trait to access the theme from App context.
pub trait ActiveTheme {
    fn theme(&self) -> &Arc<Theme>;
    fn colors(&self) -> &ThemeColors;
    fn status(&self) -> &StatusColors;
    /// The code font: `cx.typography().code_font()` for family, fallbacks
    /// and ligature features, `.code_font_size()` for its size.
    fn typography(&self) -> &Typography;
}

impl ActiveTheme for App {
    fn theme(&self) -> &Arc<Theme> {
        self.global::<ThemeState>().theme()
    }

    fn colors(&self) -> &ThemeColors {
        &self.global::<ThemeState>().theme().colors
    }

    fn status(&self) -> &StatusColors {
        &self.global::<ThemeState>().theme().status
    }

    fn typography(&self) -> &Typography {
        self.global::<Typography>()
    }
}

/// Read every user theme in the config directory. Disk work: call it off the
/// UI thread except during startup, before the first window exists.
pub fn load_user_themes() -> Vec<Theme> {
    let themes_dir = crate::json_theme::themes_dir();
    let Ok(entries) = std::fs::read_dir(&themes_dir) else {
        return Vec::new();
    };
    let mut themes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(json) => match crate::json_theme::load_theme_from_json(&json) {
                Ok(theme) => {
                    log::info!("Loaded custom theme: {}", theme.name);
                    themes.push(theme);
                }
                Err(e) => log::warn!("Failed to parse theme {}: {}", path.display(), e),
            },
            Err(e) => log::warn!("Failed to read theme {}: {}", path.display(), e),
        }
    }
    themes
}

/// Initialize the theme system. Must be called during app init, before any
/// window opens.
///
/// Built-in themes come from [`builtin_themes`]; user themes in the config
/// directory are loaded on top, replacing a built-in only when their names
/// match. Call [`follow_settings`] once the settings are loaded to show the
/// configured theme and fonts.
pub fn init(cx: &mut App) {
    let mut available = builtin_themes();
    for theme in load_user_themes() {
        upsert_theme_by_name(&mut available, Arc::new(theme));
    }

    let active = available[0].clone();
    let system = Appearance::from(cx.window_appearance());
    cx.set_global(ThemeState {
        active,
        available,
        system,
        applied: None,
    });
    cx.set_global(Typography::default());
}

/// The code font the settings ask for, as a key that changes only when one
/// of the code font settings does.
fn typography_key(settings: &AppSettings) -> (String, u32, bool) {
    (
        settings.code_font.clone(),
        settings.code_font_size,
        settings.code_font_ligatures,
    )
}

/// Show the configured theme and code font now, and again whenever the
/// settings change. Call once, after both [`init`] and
/// `rgitui_settings::init`.
pub fn follow_settings(cx: &mut App) {
    let mut typography = None;
    sync_with_settings(&mut typography, cx);
    cx.observe_global::<SettingsState>(move |cx| sync_with_settings(&mut typography, cx))
        .detach();
}

fn sync_with_settings(typography: &mut Option<(String, u32, bool)>, cx: &mut App) {
    let Some(settings) = cx.try_global::<SettingsState>().map(|s| s.settings()) else {
        return;
    };
    let choice = ThemeChoice::from_settings(settings);
    let key = typography_key(settings);
    let mut changed = false;
    if typography.as_ref() != Some(&key) {
        cx.set_global(Typography::new(&key.0, key.1, key.2));
        *typography = Some(key);
        changed = true;
    }
    if cx.has_global::<ThemeState>() {
        changed |= cx.update_global::<ThemeState, _>(|state, _| state.apply_choice(&choice));
    }
    if changed {
        cx.refresh_windows();
    }
}

/// Re-apply the configured theme: after a user theme was added, replaced or
/// removed, so the active theme picks up the change.
pub fn reapply_settings_theme(cx: &mut App) {
    let Some(choice) = cx
        .try_global::<SettingsState>()
        .map(|s| ThemeChoice::from_settings(s.settings()))
    else {
        return;
    };
    let changed = cx.update_global::<ThemeState, _>(|state, _| {
        state.applied = None;
        state.apply_choice(&choice)
    });
    if changed {
        cx.refresh_windows();
    }
}

/// Follow the system's light or dark appearance through `window`: Auto
/// switches theme when the system does. Call once, for the main window.
pub fn follow_window_appearance(window: &mut Window, cx: &mut App) {
    set_system_appearance(window.appearance().into(), cx);
    window
        .observe_window_appearance(|window, cx| {
            set_system_appearance(window.appearance().into(), cx);
        })
        .detach();
}

fn set_system_appearance(appearance: Appearance, cx: &mut App) {
    let Some(choice) = cx
        .try_global::<SettingsState>()
        .map(|s| ThemeChoice::from_settings(s.settings()))
    else {
        return;
    };
    let changed = cx.update_global::<ThemeState, _>(|state, _| {
        state.system = appearance;
        state.apply_choice(&choice)
    });
    if changed {
        cx.refresh_windows();
    }
}

/// The dimming behind a dialog or overlay: black at a fixed strength, so it
/// darkens light and dark themes alike instead of washing a light one out.
pub fn modal_backdrop() -> Hsla {
    Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: 0.35,
    }
}

/// The font the interface is drawn in, published by the workspace.
///
/// gpui inherits a font only from an element's ancestors, and a tooltip is
/// drawn as a root of its own, so without this it fell back to the
/// platform's sans while the rest of the window used the configured UI font.
pub struct UiFont(pub gpui::Font);

impl Global for UiFont {}

// -- Elevation helpers --

/// Elevation levels for layered surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevationIndex {
    Background,
    Surface,
    ElevatedSurface,
    ModalSurface,
}

impl ElevationIndex {
    pub fn bg(&self, cx: &App) -> Hsla {
        let colors = cx.colors();
        match self {
            ElevationIndex::Background => colors.background,
            ElevationIndex::Surface => colors.surface_background,
            ElevationIndex::ElevatedSurface => colors.elevated_surface_background,
            ElevationIndex::ModalSurface => colors.elevated_surface_background,
        }
    }

    /// Shadows for this level, after Zed's `ElevationIndex::shadow`
    /// (`crates/ui/src/styles/elevation.rs`, dark-theme values). Surfaces
    /// that sit in the layout cast none; only floating layers do, and a
    /// modal's is deep enough to separate it from a popover beneath it.
    pub fn shadow(&self) -> Vec<BoxShadow> {
        let black = |a: f32| Hsla {
            h: 0.0,
            s: 0.0,
            l: 0.0,
            a,
        };
        let shadow = |y: f32, blur: f32, alpha: f32| BoxShadow {
            color: black(alpha),
            offset: point(px(0.), px(y)),
            blur_radius: px(blur),
            spread_radius: px(0.),
            inset: false,
        };
        match self {
            ElevationIndex::Background | ElevationIndex::Surface => vec![],
            ElevationIndex::ElevatedSurface => vec![shadow(2., 3., 0.12), shadow(1., 0., 0.06)],
            ElevationIndex::ModalSurface => vec![
                shadow(2., 3., 0.12),
                shadow(3., 6., 0.08),
                shadow(6., 12., 0.04),
                shadow(20., 25., 0.12),
            ],
        }
    }
}

/// Extension trait providing Zed-like styling helpers on any Styled element.
pub trait StyledExt: Styled + Sized {
    /// Horizontal flex layout with centered items.
    fn h_flex(self) -> Self {
        self.flex().flex_row().items_center()
    }

    /// Vertical flex layout.
    fn v_flex(self) -> Self {
        self.flex().flex_col()
    }

    /// Surface elevation — panels, tab bars.
    fn elevation_1(self, cx: &App) -> Self {
        let colors = cx.colors();
        let shadows = ElevationIndex::Surface.shadow();
        self.bg(colors.surface_background)
            .rounded(Radius::LARGE)
            .border_1()
            .border_color(colors.border)
            .shadow(shadows)
    }

    /// Elevated surface — dropdowns, menus, floating panels.
    fn elevation_2(self, cx: &App) -> Self {
        let colors = cx.colors();
        let shadows = ElevationIndex::ElevatedSurface.shadow();
        self.bg(colors.elevated_surface_background)
            .rounded(Radius::LARGE)
            .border_1()
            .border_color(colors.border)
            .shadow(shadows)
    }

    /// Modal surface — dialogs, modals.
    fn elevation_3(self, cx: &App) -> Self {
        let colors = cx.colors();
        let shadows = ElevationIndex::ModalSurface.shadow();
        self.bg(colors.elevated_surface_background)
            .rounded(Radius::LARGE)
            .border_1()
            .border_color(colors.border)
            .shadow(shadows)
    }

    /// Corner radius for chips, badges and inputs.
    fn rounded_small(self) -> Self {
        self.rounded(Radius::SMALL)
    }

    /// Corner radius for buttons and list rows.
    fn rounded_medium(self) -> Self {
        self.rounded(Radius::MEDIUM)
    }

    /// Corner radius for overlays: menus, popovers, dialogs.
    fn rounded_large(self) -> Self {
        self.rounded(Radius::LARGE)
    }

    /// Draw text in the code font (family, fallbacks, ligature setting),
    /// keeping the element's own text size and weight. The drop-in
    /// replacement for `.font_family("Lilex")`.
    fn code_font_family(mut self, cx: &App) -> Self {
        let font = cx.typography().code_font();
        let style = self.text_style();
        style.font_family = Some(font.family.clone());
        style.font_features = Some(font.features.clone());
        style.font_fallbacks = font.fallbacks.clone();
        self
    }

    /// Draw text in the code font at the code font size: for code, hashes
    /// and paths that are not sized to sit in a rem-scaled row.
    fn code_text(self, cx: &App) -> Self {
        let size = cx.typography().code_font_size();
        self.code_font_family(cx).text_size(size)
    }

    /// Apply a primary border using the theme's main border color.
    fn border_primary(self, cx: &App) -> Self {
        let colors = cx.colors();
        self.border_1().border_color(colors.border)
    }

    /// Apply a muted/subtle border using the theme's variant border color.
    fn border_muted(self, cx: &App) -> Self {
        let colors = cx.colors();
        self.border_1().border_color(colors.border_variant)
    }

    /// Apply a focused border using the theme's focused border color.
    fn border_focused_style(self, cx: &App) -> Self {
        let colors = cx.colors();
        self.border_1().border_color(colors.border_focused)
    }

    /// Apply the muted text color from the active theme.
    fn text_color_muted(self, cx: &App) -> Self {
        let colors = cx.colors();
        self.text_color(colors.text_muted)
    }
}

impl<E: Styled> StyledExt for E {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backdrop_dims_with_black_in_every_appearance() {
        let dimmed = modal_backdrop();
        assert_eq!(dimmed.l, 0.0, "black, never the theme's own background");
        assert!(
            dimmed.a > 0.2 && dimmed.a < 0.5,
            "dims without blacking out"
        );
    }

    fn named(name: &str, appearance: Appearance) -> Arc<Theme> {
        let palette = crate::builtin::catppuccin_mocha();
        Arc::new(Theme::from_palette(name, appearance, &palette))
    }

    fn choice(mode: AppearanceMode, theme: &str, light: &str, dark: &str) -> ThemeChoice {
        ThemeChoice {
            mode,
            theme: theme.into(),
            light_theme: light.into(),
            dark_theme: dark.into(),
            accent_color: String::new(),
        }
    }

    #[test]
    fn auto_follows_the_system_between_the_light_and_dark_slots() {
        let available = builtin_themes();
        let c = choice(AppearanceMode::Auto, "", "GitHub Light", "Nord");
        assert_eq!(
            resolve_theme_name(&c, Appearance::Light, &available),
            "GitHub Light"
        );
        assert_eq!(resolve_theme_name(&c, Appearance::Dark, &available), "Nord");
    }

    #[test]
    fn a_fixed_mode_ignores_the_system() {
        let available = builtin_themes();
        let c = choice(AppearanceMode::Dark, "", "GitHub Light", "Nord");
        assert_eq!(
            resolve_theme_name(&c, Appearance::Light, &available),
            "Nord"
        );
        let c = choice(AppearanceMode::Light, "", "GitHub Light", "Nord");
        assert_eq!(
            resolve_theme_name(&c, Appearance::Dark, &available),
            "GitHub Light"
        );
    }

    #[test]
    fn an_empty_slot_falls_back_to_the_last_pick_of_that_appearance_then_the_default() {
        let available = builtin_themes();
        // Settings from before per-appearance themes: only `theme` is set.
        let c = choice(AppearanceMode::Auto, "Dracula", "", "");
        assert_eq!(
            resolve_theme_name(&c, Appearance::Dark, &available),
            "Dracula"
        );
        assert_eq!(
            resolve_theme_name(&c, Appearance::Light, &available),
            DEFAULT_LIGHT_THEME
        );
        let c = choice(AppearanceMode::Auto, "", "", "No Such Theme");
        assert_eq!(
            resolve_theme_name(&c, Appearance::Dark, &available),
            DEFAULT_DARK_THEME
        );
    }

    #[test]
    fn an_accent_override_applies_and_a_bad_one_is_ignored() {
        let mut c = choice(AppearanceMode::Dark, "", "", "");
        c.accent_color = "#ff8800".into();
        assert!(c.accent().is_some());
        c.accent_color = "not a colour".into();
        assert!(c.accent().is_none());
        c.accent_color = String::new();
        assert!(c.accent().is_none());
    }

    fn state(system: Appearance) -> ThemeState {
        let available = builtin_themes();
        ThemeState {
            active: available[0].clone(),
            available,
            system,
            applied: None,
        }
    }

    #[test]
    fn applying_the_same_choice_twice_does_no_work() {
        let mut state = state(Appearance::Dark);
        let c = choice(AppearanceMode::Auto, "", "", "Nord");
        assert!(state.apply_choice(&c));
        assert_eq!(state.theme().name, "Nord");
        assert!(!state.apply_choice(&c), "an unrelated settings change");
    }

    #[test]
    fn the_system_appearance_picks_the_slot_and_an_accent_patches_the_theme() {
        let mut state = state(Appearance::Light);
        let mut c = choice(AppearanceMode::Auto, "", "GitHub Light", "Nord");
        c.accent_color = "#ff8800".into();
        assert!(state.apply_choice(&c));
        assert_eq!(state.theme().name, "GitHub Light");
        assert_eq!(
            crate::hsla_to_hex(state.theme().colors.accent),
            "#ff8800",
            "the override is the fill"
        );
        let listed = state
            .available_themes()
            .iter()
            .find(|t| t.name == "GitHub Light")
            .expect("listed");
        assert_ne!(
            listed.colors.accent,
            state.theme().colors.accent,
            "the list keeps the theme's own"
        );
    }

    #[test]
    fn removing_a_user_theme_that_shadowed_a_builtin_restores_the_builtin() {
        let mut state = state(Appearance::Dark);
        let shadow = named("Nord", Appearance::Light);
        state.add_themes([shadow]);
        assert!(state
            .available_themes()
            .iter()
            .any(|t| t.name == "Nord" && t.appearance == Appearance::Light));
        state.remove_theme("Nord");
        let nord = state
            .available_themes()
            .iter()
            .find(|t| t.name == "Nord")
            .expect("built-in restored");
        assert_eq!(nord.appearance, Appearance::Dark);
        state.add_themes([named("Mine", Appearance::Dark)]);
        state.remove_theme("Mine");
        assert!(!state.available_themes().iter().any(|t| t.name == "Mine"));
    }

    #[test]
    fn every_builtin_theme_has_a_unique_name_and_both_appearances_exist() {
        let themes = builtin_themes();
        let mut names: Vec<_> = themes.iter().map(|t| t.name.clone()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), themes.len());
        assert!(themes.iter().any(|t| t.appearance == Appearance::Light));
        assert_eq!(themes[0].name, DEFAULT_DARK_THEME);
    }

    #[test]
    fn upsert_theme_by_name_replaces_existing_theme() {
        let mut available = builtin_themes();
        let replacement = named("Catppuccin Mocha", Appearance::Light);

        upsert_theme_by_name(&mut available, replacement.clone());

        assert_eq!(available.len(), builtin_themes().len());
        let stored = available
            .iter()
            .find(|theme| theme.name == "Catppuccin Mocha")
            .expect("replacement theme should be present");
        assert_eq!(stored.appearance, Appearance::Light);
    }

    #[test]
    fn upsert_theme_by_name_inserts_new_theme() {
        let mut available = builtin_themes();
        let initial_len = available.len();
        let new_theme = named("My Custom Theme", Appearance::Dark);

        upsert_theme_by_name(&mut available, new_theme.clone());

        assert_eq!(available.len(), initial_len + 1);
        let stored = available
            .iter()
            .find(|theme| theme.name == "My Custom Theme")
            .expect("new theme should be present");
        assert_eq!(stored.appearance, Appearance::Dark);
        // Existing themes should be unaffected
        assert!(available.iter().any(|t| t.name == "Catppuccin Mocha"));
    }
}
