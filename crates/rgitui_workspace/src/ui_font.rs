//! The font the interface is drawn in, resolved once for every window.
//!
//! The main window and the settings window are separate roots, and gpui
//! inherits a font only from an element's ancestors. The settings window used
//! to set none, so it fell back to the platform's proportional sans while the
//! main window drew in the configured UI font. Both roots now ask
//! [`UiFontCache::font`], so they cannot disagree.

use gpui::{App, Font, FontFallbacks, SharedString};

/// The family used when the `ui_font` setting is empty: the bundled IBM Plex
/// Sans. Code, hashes and paths use the code font instead
/// (`rgitui_theme::Typography`).
pub(crate) const DEFAULT_UI_FONT: &str = "IBM Plex Sans";

/// The UI font, rebuilt only when the configured family or the language
/// changes. Building a [`Font`] allocates its fallback list, and a root
/// renders every frame.
#[derive(Default)]
pub(crate) struct UiFontCache {
    built: Option<(String, String, Font)>,
}

impl UiFontCache {
    /// The UI font for the current settings and language.
    pub(crate) fn font(&mut self, cx: &App) -> Font {
        let primary = cx
            .try_global::<rgitui_settings::SettingsState>()
            .map(|state| state.settings().ui_font.clone())
            .filter(|family| !family.is_empty())
            .unwrap_or_else(|| DEFAULT_UI_FONT.to_string());
        let locale_id = cx
            .try_global::<rgitui_i18n::ActiveLanguage>()
            .map(|language| language.locale().id.clone())
            .unwrap_or_default();

        match &self.built {
            Some((family, locale, font)) if *family == primary && *locale == locale_id => {
                font.clone()
            }
            _ => {
                let font = build_ui_font(&primary, &locale_id);
                self.built = Some((primary, locale_id, font.clone()));
                font
            }
        }
    }
}

/// `primary` with the fallbacks for `locale_id`, never listing `primary` as
/// its own fallback.
pub(crate) fn build_ui_font(primary: &str, locale_id: &str) -> Font {
    let fallbacks: Vec<String> = ui_font_fallbacks(locale_id)
        .into_iter()
        .filter(|family| *family != primary)
        .map(str::to_string)
        .collect();

    let mut font = gpui::font(SharedString::from(primary.to_string()));
    font.fallbacks = Some(FontFallbacks::from_fonts(fallbacks));
    font
}

/// Fallback families for the UI font.
///
/// The bundled sans comes first, then each platform's own interface sans, so
/// a configured family that is missing degrades to a proportional face
/// rather than a monospace one. A
/// Simplified Chinese UI adds that script's fonts at the end, so Han characters
/// get Simplified glyph shapes rather than whatever the platform picks first.
/// They are left out for every other language: the platform's own fallback
/// chooses shapes for the user's language, and Japanese or Traditional Chinese
/// text in an English UI must not be drawn with Simplified glyphs. Missing
/// families are skipped, so listing fonts an install lacks is harmless.
fn ui_font_fallbacks(locale_id: &str) -> Vec<&'static str> {
    let mut families = vec![
        DEFAULT_UI_FONT,
        #[cfg(target_os = "windows")]
        "Segoe UI",
        #[cfg(target_os = "macos")]
        "Helvetica Neue",
        #[cfg(target_os = "linux")]
        "Cantarell",
        #[cfg(target_os = "linux")]
        "Noto Sans",
        #[cfg(target_os = "linux")]
        "DejaVu Sans",
        "Arial",
    ];
    if rgitui_i18n::locale_script(locale_id).as_deref() == Some("hans") {
        families.extend([
            #[cfg(target_os = "windows")]
            "Microsoft YaHei UI",
            #[cfg(target_os = "windows")]
            "Microsoft YaHei",
            #[cfg(target_os = "macos")]
            "PingFang SC",
            #[cfg(target_os = "macos")]
            "Hiragino Sans GB",
            "Noto Sans CJK SC",
            "Noto Sans SC",
            "Source Han Sans SC",
            "WenQuanYi Micro Hei",
            "WenQuanYi Zen Hei",
            "Droid Sans Fallback",
        ]);
    }
    families
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_font_fallbacks_add_chinese_fonts_only_for_a_simplified_chinese_ui() {
        let english = ui_font_fallbacks("en");
        assert!(!english.contains(&"Noto Sans CJK SC"));
        assert_eq!(english.first(), Some(&DEFAULT_UI_FONT));
        assert_eq!(english.last(), Some(&"Arial"));

        let chinese = ui_font_fallbacks("zh-CN");
        assert!(chinese.contains(&"Noto Sans CJK SC"));
        assert!(chinese.starts_with(&english));

        assert_eq!(ui_font_fallbacks("zh-TW"), english);
        assert_eq!(ui_font_fallbacks("ja"), english);
    }

    #[test]
    fn the_primary_font_is_not_its_own_fallback() {
        let font = build_ui_font(DEFAULT_UI_FONT, "en");
        let fallbacks = font.fallbacks.expect("fallbacks set");
        assert!(!fallbacks
            .fallback_list()
            .iter()
            .any(|f| f == DEFAULT_UI_FONT));
    }
}
