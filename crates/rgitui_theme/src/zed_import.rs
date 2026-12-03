//! Import a Zed theme file.
//!
//! A Zed theme family is `{ "themes": [ { "name", "appearance", "style" } ] }`.
//! Our [`crate::ThemeColors`] fields are Zed's style keys with the dots
//! replaced by underscores (`border.variant` is `border_variant`,
//! `elevated_surface.background` is `elevated_surface_background`), except
//! the version-control keys, which we shorten (`version_control.added` is
//! `vc_added`). The status colours share the same flat namespace, and the
//! `players` cursors become the graph's lane colours. Keys a theme leaves
//! out are derived, as for any of our own theme files.

use std::collections::HashMap;

use anyhow::{anyhow, Result};
use gpui::Hsla;
use serde::Deserialize;
use serde_json::Value;

use crate::colors::hex_to_hsla_strict;
use crate::json_theme::{parse_appearance, theme_from_keys};
use crate::theme::Theme;

#[derive(Debug, Deserialize)]
struct ZedThemeFamily {
    themes: Vec<ZedTheme>,
}

#[derive(Debug, Deserialize)]
struct ZedTheme {
    name: String,
    appearance: String,
    #[serde(default)]
    style: serde_json::Map<String, Value>,
}

/// Our field name for a Zed style key.
fn field_name(zed_key: &str) -> String {
    let flat = zed_key.replace('.', "_");
    match flat.strip_prefix("version_control_") {
        Some(rest) => format!("vc_{rest}"),
        None => flat,
    }
}

/// The lane colours: each player's cursor colour, in order.
fn player_cursors(style: &serde_json::Map<String, Value>) -> Vec<Hsla> {
    style
        .get("players")
        .and_then(Value::as_array)
        .map(|players| {
            players
                .iter()
                .filter_map(|player| player.get("cursor"))
                .filter_map(Value::as_str)
                .filter_map(hex_to_hsla_strict)
                .collect()
        })
        .unwrap_or_default()
}

/// Every theme in a Zed theme family file.
pub fn themes_from_zed_json(json: &str) -> Result<Vec<Theme>> {
    let family: ZedThemeFamily = serde_json::from_str(json)?;
    if family.themes.is_empty() {
        return Err(anyhow!("the file has no themes"));
    }
    family
        .themes
        .into_iter()
        .map(|theme| {
            let appearance = parse_appearance(&theme.appearance)?;
            let keys: HashMap<String, Value> = theme
                .style
                .iter()
                .filter(|(_, value)| value.is_string())
                .map(|(key, value)| (field_name(key), value.clone()))
                .collect();
            let lanes = player_cursors(&theme.style);
            theme_from_keys(theme.name, appearance, &keys, &keys, Some(&lanes))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colors::hsla_to_hex;

    const FAMILY: &str = r##"{
        "name": "Example",
        "author": "someone",
        "themes": [
            {
                "name": "Example Dark",
                "appearance": "dark",
                "style": {
                    "background": "#202020ff",
                    "text": "#eeeeeeff",
                    "border.variant": "#303030ff",
                    "elevated_surface.background": "#2a2a2aff",
                    "version_control.added": "#00aa00ff",
                    "text.accent": "#4488ffff",
                    "error": "#ff4444ff",
                    "hint.background": null,
                    "players": [
                        { "cursor": "#ff0000ff", "background": "#ff0000ff", "selection": "#ff00003d" },
                        { "cursor": "#00ccffff", "background": "#00ccffff", "selection": "#00ccff3d" }
                    ],
                    "accents": ["#123456ff"]
                }
            },
            {
                "name": "Example Light",
                "appearance": "light",
                "style": { "background": "#fafafaff", "text": "#111111ff" }
            }
        ]
    }"##;

    #[test]
    fn zed_keys_map_onto_our_fields() {
        assert_eq!(field_name("border.variant"), "border_variant");
        assert_eq!(
            field_name("elevated_surface.background"),
            "elevated_surface_background"
        );
        assert_eq!(field_name("version_control.added"), "vc_added");
        assert_eq!(
            field_name("scrollbar.thumb.hover_background"),
            "scrollbar_thumb_hover_background"
        );
    }

    #[test]
    fn every_theme_in_the_family_is_imported() {
        let themes = themes_from_zed_json(FAMILY).expect("parses");
        assert_eq!(themes.len(), 2);
        let dark = &themes[0];
        assert_eq!(dark.name, "Example Dark");
        assert_eq!(hsla_to_hex(dark.colors.border_variant), "#303030");
        assert_eq!(
            hsla_to_hex(dark.colors.elevated_surface_background),
            "#2a2a2a"
        );
        assert_eq!(hsla_to_hex(dark.colors.vc_added), "#00aa00");
        assert_eq!(hsla_to_hex(dark.status.error), "#ff4444");
        assert_eq!(hsla_to_hex(dark.colors.lane(0)), "#ff0000");
        assert_eq!(themes[1].appearance, crate::Appearance::Light);
    }

    #[test]
    fn a_file_without_themes_is_refused() {
        assert!(themes_from_zed_json(r#"{ "themes": [] }"#).is_err());
        assert!(themes_from_zed_json("not json").is_err());
    }
}
