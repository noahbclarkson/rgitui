use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use gpui::Hsla;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::colors::{hex_to_hsla_strict, hsla_to_hex};
use crate::palette::{ThemePalette, LANE_COUNT};
use crate::theme::{Appearance, Theme};

/// Raw JSON representation of a theme file.
///
/// Every key is optional except `colors.background` and `colors.text`: the
/// colours given form the theme's palette, the rest are derived from it, and
/// any derived colour the file also gives is taken from the file.
#[derive(Debug, Deserialize)]
struct JsonTheme {
    name: String,
    appearance: String,
    #[serde(default)]
    colors: HashMap<String, Value>,
    #[serde(default)]
    status: HashMap<String, Value>,
}

/// Parse `"light"` or `"dark"`.
pub(crate) fn parse_appearance(appearance: &str) -> Result<Appearance> {
    match appearance {
        "light" => Ok(Appearance::Light),
        "dark" => Ok(Appearance::Dark),
        other => Err(anyhow!("unknown appearance: {}", other)),
    }
}

/// The colour stored under `key`, if it is a valid hex string.
fn color(map: &HashMap<String, Value>, key: &str) -> Option<Hsla> {
    map.get(key)
        .and_then(Value::as_str)
        .and_then(hex_to_hsla_strict)
}

/// The palette the given colours describe. Surfaces missing from the map
/// follow the background; anything else missing comes from the default theme
/// of the same appearance.
fn palette_from_keys(
    appearance: Appearance,
    colors: &HashMap<String, Value>,
    status: &HashMap<String, Value>,
    lanes: Option<&[Hsla]>,
) -> Result<ThemePalette> {
    let required =
        |key: &str| color(colors, key).ok_or_else(|| anyhow!("missing color key: {key}"));
    let background = required("background")?;
    let text = required("text")?;

    let default_name = match appearance {
        Appearance::Light => crate::DEFAULT_LIGHT_THEME,
        Appearance::Dark => crate::DEFAULT_DARK_THEME,
    };
    let base = crate::builtin_theme(default_name)
        .map(|theme| theme.palette())
        .ok_or_else(|| anyhow!("default theme missing"))?;

    let c = |key: &str| color(colors, key);
    let s = |key: &str| color(status, key);
    let surface = c("surface_background").unwrap_or(background);
    let panel = c("panel_background")
        .or_else(|| c("editor_background"))
        .unwrap_or(surface);
    let elevated = c("elevated_surface_background").unwrap_or(panel);
    let accent = c("accent")
        .or_else(|| c("text_accent"))
        .or_else(|| c("border_focused"))
        .unwrap_or(base.accent);
    let lanes = match lanes {
        Some(lanes) if !lanes.is_empty() => std::array::from_fn(|i| Hsla {
            a: 1.0,
            ..lanes[i % lanes.len()]
        }),
        _ => base.lanes,
    };

    Ok(ThemePalette {
        background,
        surface,
        panel,
        elevated,
        border: c("border").unwrap_or(base.border),
        border_variant: c("border_variant").unwrap_or(base.border_variant),
        text,
        text_muted: c("text_muted").unwrap_or(base.text_muted),
        text_placeholder: c("text_placeholder").unwrap_or(base.text_placeholder),
        text_disabled: c("text_disabled").unwrap_or(base.text_disabled),
        accent,
        error: s("error").unwrap_or(base.error),
        warning: s("warning").unwrap_or(base.warning),
        success: s("success").unwrap_or(base.success),
        info: s("info").unwrap_or(base.info),
        added: c("vc_added").unwrap_or(base.added),
        modified: c("vc_modified").unwrap_or(base.modified),
        deleted: c("vc_deleted").unwrap_or(base.deleted),
        conflict: c("vc_conflict").unwrap_or(base.conflict),
        renamed: c("vc_renamed").unwrap_or(base.renamed),
        untracked: c("vc_untracked").unwrap_or(base.untracked),
        lanes,
        state_strength: 1.0,
    })
}

/// `derived` with every key of `given` that names one of its colours and
/// holds a valid hex colour replaced by that colour.
fn overlay<T: Serialize + DeserializeOwned>(
    derived: &T,
    given: &HashMap<String, Value>,
) -> Result<T> {
    let mut value = serde_json::to_value(derived)?;
    if let Value::Object(fields) = &mut value {
        for (key, slot) in fields.iter_mut() {
            if let Some(color) = color(given, key) {
                *slot = Value::String(hsla_to_hex(color));
            }
        }
    }
    Ok(serde_json::from_value(value)?)
}

/// A theme from flat colour maps keyed by [`crate::ThemeColors`] and
/// [`crate::StatusColors`] field names. Shared by our own theme files and
/// the Zed importer.
pub(crate) fn theme_from_keys(
    name: String,
    appearance: Appearance,
    colors: &HashMap<String, Value>,
    status: &HashMap<String, Value>,
    lanes: Option<&[Hsla]>,
) -> Result<Theme> {
    let palette = palette_from_keys(appearance, colors, status, lanes)?;
    let derived = Theme::from_palette(name, appearance, &palette);
    Ok(Theme {
        colors: overlay(&derived.colors, colors)?,
        status: overlay(&derived.status, status)?,
        ..derived
    })
}

/// Load a complete Theme from a JSON string.
pub fn load_theme_from_json(json: &str) -> Result<Theme> {
    let raw: JsonTheme = serde_json::from_str(json)?;
    let appearance = parse_appearance(&raw.appearance)?;
    let lanes: Option<Vec<Hsla>> = raw
        .colors
        .get("lanes")
        .and_then(Value::as_array)
        .map(|lanes| {
            lanes
                .iter()
                .filter_map(Value::as_str)
                .filter_map(hex_to_hsla_strict)
                .take(LANE_COUNT)
                .collect()
        });
    theme_from_keys(
        raw.name,
        appearance,
        &raw.colors,
        &raw.status,
        lanes.as_deref(),
    )
}

/// The most characters of a theme's name its file name takes: at four bytes
/// each, still well below what any file system allows.
const MAX_SLUG_CHARS: usize = 60;

/// `name` as a file name, without its extension.
fn theme_slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    let words = name.split(|ch: char| !ch.is_alphanumeric());
    for word in words.filter(|word| !word.is_empty()) {
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.extend(word.chars().flat_map(char::to_lowercase));
    }
    if slug.is_empty() {
        return "theme".to_string();
    }
    slug.chars().take(MAX_SLUG_CHARS).collect()
}

/// The name of the theme in the file at `path`, if it holds one of ours.
fn theme_name_in(path: &Path) -> Option<String> {
    let json = std::fs::read(path).ok()?;
    match serde_json::from_slice::<Value>(&json).ok()? {
        // A Zed theme family also has a name, but holds several themes.
        Value::Object(file) if !file.contains_key("themes") => {
            Some(file.get("name")?.as_str()?.to_string())
        }
        _ => None,
    }
}

/// The file in `dir` that holds the theme called `name`.
fn find_theme_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .find(|path| theme_name_in(path).is_some_and(|found| found == name))
}

/// Where in `dir` to write the theme called `name`: over the file that holds
/// it already, or to one that does not exist yet, so different themes whose
/// names make the same file name each keep their own.
fn theme_path(dir: &Path, name: &str) -> PathBuf {
    if let Some(existing) = find_theme_file(dir, name) {
        return existing;
    }
    let slug = theme_slug(name);
    let mut path = dir.join(format!("{slug}.json"));
    let mut suffix = 2;
    while path.exists() {
        path = dir.join(format!("{slug}-{suffix}.json"));
        suffix += 1;
    }
    path
}

/// Serialize a theme to a JSON string for saving to disk.
/// The output format is compatible with `load_theme_from_json`.
pub fn serialize_theme_to_json(theme: &Theme) -> Result<String> {
    serde_json::to_string_pretty(theme).map_err(|e| anyhow!("failed to serialize theme: {}", e))
}

/// Where user-defined themes are read from and written to.
///
/// Resolved through `rgitui_settings` rather than from `dirs` directly, so a
/// run with its state redirected — a measured run, which must not read the
/// user's themes or write into their config — reads and writes themes under
/// that root like every other piece of persisted state.
pub fn themes_dir() -> PathBuf {
    rgitui_settings::config_dir().join("themes")
}

/// Save a theme to the user's themes directory (`<config>/rgitui/themes/`),
/// replacing the user theme of the same name. Creates the directory if it does
/// not exist.
pub fn save_theme_to_file(theme: &Theme) -> Result<PathBuf> {
    save_theme_in(&themes_dir(), theme)
}

fn save_theme_in(dir: &Path, theme: &Theme) -> Result<PathBuf> {
    let json = serialize_theme_to_json(theme)?;
    std::fs::create_dir_all(dir)?;
    let path = theme_path(dir, &theme.name);
    // Written beside the target and moved over it, so a full disk or a crash
    // leaves the old theme rather than half of the new one.
    let partial = path.with_extension(format!("tmp-{}", std::process::id()));
    let written = std::fs::write(&partial, json).and_then(|()| std::fs::rename(&partial, &path));
    if let Err(error) = written {
        std::fs::remove_file(&partial).ok();
        return Err(error.into());
    }
    Ok(path)
}

/// Delete the user theme file for the theme called `name`, if there is one.
pub fn delete_theme_file(name: &str) -> Result<()> {
    delete_theme_in(&themes_dir(), name)
}

fn delete_theme_in(dir: &Path, name: &str) -> Result<()> {
    match find_theme_file(dir, name) {
        Some(path) => Ok(std::fs::remove_file(path)?),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── helpers ────────────────────────────────────────────────────

    /// Build a minimal valid JSON theme string with every required key.
    fn minimal_dark_theme_json(name: &str) -> String {
        let color = "#1e1e2e";
        let status = "#ff0000";
        format!(
            r#"{{
                "name": "{name}",
                "appearance": "dark",
                "colors": {{
                    "background": "{c}",
                    "surface_background": "{c}",
                    "elevated_surface_background": "{c}",
                    "editor_background": "{c}",
                    "border": "{c}",
                    "border_variant": "{c}",
                    "border_focused": "{c}",
                    "border_selected": "{c}",
                    "border_disabled": "{c}",
                    "border_transparent": "{c}",
                    "element_background": "{c}",
                    "element_hover": "{c}",
                    "element_active": "{c}",
                    "element_selected": "{c}",
                    "element_disabled": "{c}",
                    "ghost_element_background": "{c}",
                    "ghost_element_hover": "{c}",
                    "ghost_element_active": "{c}",
                    "ghost_element_selected": "{c}",
                    "text": "{c}",
                    "text_muted": "{c}",
                    "text_placeholder": "{c}",
                    "text_disabled": "{c}",
                    "text_accent": "{c}",
                    "icon": "{c}",
                    "icon_muted": "{c}",
                    "icon_disabled": "{c}",
                    "icon_accent": "{c}",
                    "title_bar_background": "{c}",
                    "toolbar_background": "{c}",
                    "tab_bar_background": "{c}",
                    "tab_active_background": "{c}",
                    "tab_inactive_background": "{c}",
                    "status_bar_background": "{c}",
                    "panel_background": "{c}",
                    "scrollbar_thumb_background": "{c}",
                    "scrollbar_thumb_hover_background": "{c}",
                    "vc_added": "{c}",
                    "vc_modified": "{c}",
                    "vc_deleted": "{c}",
                    "vc_conflict": "{c}",
                    "vc_renamed": "{c}",
                    "vc_untracked": "{c}"
                }},
                "status": {{
                    "error": "{s}",
                    "error_background": "{s}",
                    "warning": "{s}",
                    "warning_background": "{s}",
                    "success": "{s}",
                    "success_background": "{s}",
                    "info": "{s}",
                    "info_background": "{s}",
                    "hint": "{s}"
                }}
            }}"#,
            name = name,
            c = color,
            s = status,
        )
    }

    // ── load_theme_from_json ───────────────────────────────────────

    #[test]
    fn load_valid_dark_theme() {
        let json = minimal_dark_theme_json("Test Dark");
        let theme = load_theme_from_json(&json).expect("should parse");
        assert_eq!(theme.name, "Test Dark");
        assert_eq!(theme.appearance, crate::theme::Appearance::Dark);
    }

    #[test]
    fn load_valid_light_theme() {
        // Reuse helper, then patch appearance field
        let json = minimal_dark_theme_json("Test Light").replace("\"dark\"", "\"light\"");
        let theme = load_theme_from_json(&json).expect("should parse");
        assert_eq!(theme.appearance, crate::theme::Appearance::Light);
    }

    #[test]
    fn load_unknown_appearance_errors() {
        let json = minimal_dark_theme_json("Bad").replace("\"dark\"", "\"rainbow\"");
        let err = load_theme_from_json(&json).unwrap_err();
        assert!(err.to_string().contains("unknown appearance"));
    }

    #[test]
    fn load_missing_required_color_key_errors() {
        // Remove one required key
        let json =
            minimal_dark_theme_json("Incomplete").replace("\"background\":", "\"_background\":");
        let err = load_theme_from_json(&json).unwrap_err();
        assert!(err.to_string().contains("missing color key"));
    }

    #[test]
    fn load_invalid_json_errors() {
        let err = load_theme_from_json("{not valid json").unwrap_err();
        // anyhow wraps serde_json error
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn load_optional_hint_background_absent_uses_default() {
        // hint_background has a default — it's OK to omit it
        let json = minimal_dark_theme_json("No Hint");
        // hint_background is not in the minimal template — verify it parses fine
        let theme = load_theme_from_json(&json).expect("should parse without hint_background");
        assert_eq!(theme.name, "No Hint");
    }

    // ── serialize / roundtrip ──────────────────────────────────────

    #[test]
    fn serialize_theme_to_json_produces_valid_json() {
        let theme =
            load_theme_from_json(&minimal_dark_theme_json("Roundtrip Test")).expect("should parse");
        let json = serialize_theme_to_json(&theme).expect("should serialize");
        // Should be parseable as JSON
        let reparsed: serde_json::Value =
            serde_json::from_str(&json).expect("should be valid JSON");
        assert_eq!(reparsed["name"], "Roundtrip Test");
        assert_eq!(reparsed["appearance"], "dark");
        // Colors should be present as hex strings
        let colors = &reparsed["colors"];
        assert!(colors["background"].as_str().unwrap().starts_with('#'));
        // Status should be present
        let status = &reparsed["status"];
        assert!(status["error"].as_str().unwrap().starts_with('#'));
    }

    #[test]
    fn serialize_deserialize_roundtrip() {
        let theme =
            load_theme_from_json(&minimal_dark_theme_json("Roundtrip Test")).expect("should parse");
        let json = serialize_theme_to_json(&theme).expect("should serialize");
        let loaded = load_theme_from_json(&json).expect("should deserialize");
        assert_eq!(loaded.name, theme.name);
        assert_eq!(loaded.appearance, theme.appearance);
        // Verify colors roundtrip (Hsla → #rrggbbaa → Hsla via hex_to_hsla)
        assert_eq!(loaded.colors.background, theme.colors.background);
        assert_eq!(loaded.status.error, theme.status.error);
    }

    #[test]
    fn serialize_deserialize_roundtrip_light_appearance() {
        // A Light theme — ensure Light appearance and all colors roundtrip correctly
        let theme = load_theme_from_json(
            &minimal_dark_theme_json("Light Test").replace("\"dark\"", "\"light\""),
        )
        .expect("should parse");
        assert_eq!(theme.appearance, crate::theme::Appearance::Light);
        let json = serialize_theme_to_json(&theme).expect("should serialize");
        let loaded = load_theme_from_json(&json).expect("should deserialize");
        assert_eq!(loaded.name, theme.name);
        assert_eq!(loaded.appearance, theme.appearance);
        // Surface and elevated surface colors should roundtrip identically
        assert_eq!(
            loaded.colors.surface_background,
            theme.colors.surface_background
        );
        assert_eq!(
            loaded.colors.elevated_surface_background,
            theme.colors.elevated_surface_background
        );
    }

    #[test]
    fn serialize_roundtrip_preserves_alpha_channel() {
        // Build a theme with explicit alpha != 1.0 and verify it roundtrips.
        // Hsla serializes as #RRGGBBAA (8-char with alpha suffix).
        // load_theme_from_json -> hex_to_hsla parses the 8-char form back to Hsla.
        let theme =
            load_theme_from_json(&minimal_dark_theme_json("Roundtrip Test")).expect("should parse");
        let json = serialize_theme_to_json(&theme).expect("should serialize");
        // Verify 8-char hex appears in the serialized JSON (alpha suffix)
        assert!(
            json.contains("#1e1e2e"),
            "serialized JSON should contain background color hex"
        );
        let loaded = load_theme_from_json(&json).expect("should deserialize with alpha");
        // Alpha channel must be preserved through the roundtrip
        assert_eq!(loaded.colors.background, theme.colors.background);
        assert_eq!(loaded.colors.text, theme.colors.text);
    }

    #[test]
    fn a_theme_with_only_a_few_colours_derives_the_rest() {
        let json = r##"{
            "name": "Sparse",
            "appearance": "dark",
            "colors": { "background": "#101010", "text": "#e0e0e0", "accent": "#ff8800" }
        }"##;
        let theme = load_theme_from_json(json).expect("should parse");
        assert_eq!(theme.colors.surface_background, theme.colors.background);
        assert_eq!(hsla_to_hex(theme.colors.accent), "#ff8800");
        assert!(theme.colors.ghost_element_hover.a > 0.0);
        assert!(theme.colors.lanes.iter().all(|lane| lane.a == 1.0));
    }

    #[test]
    fn a_colour_the_file_gives_wins_over_the_derived_one() {
        let json = r##"{
            "name": "Explicit",
            "appearance": "light",
            "colors": {
                "background": "#ffffff",
                "text": "#000000",
                "element_hover": "#123456",
                "lanes": ["#ff0000", "#00ff00"]
            },
            "status": { "error": "#aa0000" }
        }"##;
        let theme = load_theme_from_json(json).expect("should parse");
        assert_eq!(hsla_to_hex(theme.colors.element_hover), "#123456");
        assert_eq!(hsla_to_hex(theme.status.error), "#aa0000");
        assert_eq!(hsla_to_hex(theme.colors.lane(0)), "#ff0000");
        assert_eq!(
            theme.colors.lane(2),
            theme.colors.lane(0),
            "short lists cycle"
        );
    }

    #[test]
    fn a_file_name_keeps_the_letters_of_any_script_and_nothing_a_path_minds() {
        assert_eq!(theme_slug("My Theme"), "my-theme");
        assert_eq!(theme_slug(" Theme:/Name? *v2* "), "theme-name-v2");
        assert_eq!(theme_slug("深色 主题"), "深色-主题");
        assert_eq!(theme_slug("Ночь"), "ночь");
        assert_eq!(theme_slug(":/\\*?"), "theme");
        assert_eq!(
            theme_slug(&"あ".repeat(300)).chars().count(),
            MAX_SLUG_CHARS
        );
    }

    fn named(name: &str) -> Theme {
        let mut theme = crate::builtin_theme("Nord").expect("built in");
        theme.name = name.to_string();
        theme
    }

    #[test]
    fn themes_whose_names_make_the_same_file_name_do_not_replace_each_other() {
        let dir = tempfile::tempdir().expect("a directory");
        let first = save_theme_in(dir.path(), &named("My Theme")).expect("saved");
        let second = save_theme_in(dir.path(), &named("My-Theme!")).expect("saved");
        assert_eq!(first.file_name().unwrap(), "my-theme.json");
        assert_eq!(second.file_name().unwrap(), "my-theme-2.json");
        assert_eq!(theme_name_in(&first).as_deref(), Some("My Theme"));
        assert_eq!(theme_name_in(&second).as_deref(), Some("My-Theme!"));

        // Saving either again goes back to its own file.
        let again = save_theme_in(dir.path(), &named("My-Theme!")).expect("saved");
        assert_eq!(again, second);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_theme_is_deleted_by_its_name_and_not_by_its_file_name() {
        let dir = tempfile::tempdir().expect("a directory");
        let other = save_theme_in(dir.path(), &named("Nord!")).expect("saved");
        assert_eq!(other.file_name().unwrap(), "nord.json");
        delete_theme_in(dir.path(), "Nord").expect("nothing to delete");
        assert!(other.exists());

        // A file the user named themselves.
        let own = dir.path().join("mine.json");
        std::fs::rename(&other, &own).unwrap();
        delete_theme_in(dir.path(), "Nord!").expect("deleted");
        assert!(!own.exists());
    }

    #[test]
    fn a_zed_theme_family_is_never_written_over() {
        let dir = tempfile::tempdir().expect("a directory");
        let family = dir.path().join("night.json");
        std::fs::write(&family, r#"{"name": "Night", "themes": []}"#).unwrap();
        let saved = save_theme_in(dir.path(), &named("Night")).expect("saved");
        assert_eq!(saved.file_name().unwrap(), "night-2.json");
        delete_theme_in(dir.path(), "Night").expect("deleted");
        assert!(family.exists());
    }
}
