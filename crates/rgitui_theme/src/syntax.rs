//! Colours for code, derived from the theme's own colours so that code in a
//! Gruvbox interface is coloured in Gruvbox's colours.
//!
//! Each token takes the theme colour that plays its part in most editor
//! themes — keywords the accent, strings the added green, numbers the
//! conflict orange, types the warning yellow, functions the info blue — and is
//! then held to a contrast floor against the editor background, lifted on a
//! dark theme or deepened on a light one just far enough to meet it.

use gpui::Hsla;

use crate::contrast::{MIN_SECONDARY_TEXT_CONTRAST, MIN_TEXT_CONTRAST};
use crate::palette::ensure_contrast;
use crate::theme::{Appearance, Theme};

/// The colour of each kind of token in code.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyntaxColors {
    /// Code that is none of the kinds below: identifiers, plain text.
    pub text: Hsla,
    pub comment: Hsla,
    pub keyword: Hsla,
    pub operator: Hsla,
    pub punctuation: Hsla,
    pub string: Hsla,
    /// Escapes inside strings, and regular expressions.
    pub escape: Hsla,
    pub number: Hsla,
    /// Named constants: `true`, `None`, `MAX_LEN`.
    pub constant: Hsla,
    pub type_name: Hsla,
    pub function: Hsla,
    /// Markup tags: `<div>`.
    pub tag: Hsla,
    /// Attributes and annotations: `href=`, `#[derive]`, `@Override`.
    pub attribute: Hsla,
    pub invalid: Hsla,
}

impl SyntaxColors {
    /// The code colours of `theme`, each readable on its editor background.
    pub fn for_theme(theme: &Theme) -> Self {
        let colors = &theme.colors;
        let status = &theme.status;
        let ground = [colors.editor_background];
        let lighten = theme.appearance == Appearance::Dark;
        let body = |color: Hsla| ensure_contrast(color, &ground, MIN_TEXT_CONTRAST, lighten);
        let quiet =
            |color: Hsla| ensure_contrast(color, &ground, MIN_SECONDARY_TEXT_CONTRAST, lighten);
        Self {
            text: body(colors.text),
            comment: quiet(colors.text_placeholder),
            keyword: body(colors.accent),
            operator: body(colors.vc_untracked),
            punctuation: quiet(colors.text_muted),
            string: body(colors.vc_added),
            escape: body(colors.vc_renamed),
            number: body(colors.vc_conflict),
            constant: body(colors.vc_conflict),
            type_name: body(status.warning),
            function: body(status.info),
            tag: body(colors.vc_deleted),
            attribute: body(status.warning),
            invalid: body(status.error),
        }
    }

    /// Every token colour by name, with the least contrast it must keep
    /// against the editor background.
    pub fn tokens(&self) -> [(&'static str, Hsla, f32); 14] {
        [
            ("text", self.text, MIN_TEXT_CONTRAST),
            ("comment", self.comment, MIN_SECONDARY_TEXT_CONTRAST),
            ("keyword", self.keyword, MIN_TEXT_CONTRAST),
            ("operator", self.operator, MIN_TEXT_CONTRAST),
            ("punctuation", self.punctuation, MIN_SECONDARY_TEXT_CONTRAST),
            ("string", self.string, MIN_TEXT_CONTRAST),
            ("escape", self.escape, MIN_TEXT_CONTRAST),
            ("number", self.number, MIN_TEXT_CONTRAST),
            ("constant", self.constant, MIN_TEXT_CONTRAST),
            ("type", self.type_name, MIN_TEXT_CONTRAST),
            ("function", self.function, MIN_TEXT_CONTRAST),
            ("tag", self.tag, MIN_TEXT_CONTRAST),
            ("attribute", self.attribute, MIN_TEXT_CONTRAST),
            ("invalid", self.invalid, MIN_TEXT_CONTRAST),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin_themes;
    use crate::contrast::contrast_ratio;

    #[test]
    fn every_code_colour_is_readable_on_the_editor_in_every_builtin_theme() {
        let mut bad = Vec::new();
        for theme in builtin_themes() {
            let ground = theme.colors.editor_background;
            for (name, color, min) in SyntaxColors::for_theme(&theme).tokens() {
                let ratio = contrast_ratio(color, ground);
                if ratio < min {
                    bad.push(format!("{}: {name} = {ratio:.2} (needs {min})", theme.name));
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    #[test]
    fn code_takes_its_colours_from_the_theme() {
        let themes = builtin_themes();
        let mocha = themes
            .iter()
            .find(|theme| theme.name == "Catppuccin Mocha")
            .expect("Mocha is built in");
        let latte = themes
            .iter()
            .find(|theme| theme.name == "Catppuccin Latte")
            .expect("Latte is built in");
        let dark = SyntaxColors::for_theme(mocha);
        let light = SyntaxColors::for_theme(latte);
        assert_ne!(dark.string, light.string, "each theme has its own colours");
        // Mocha's green already reads on its background, so it is kept as is.
        assert_eq!(dark.string, mocha.colors.vc_added);
        assert_ne!(dark.keyword, dark.string, "tokens are told apart");
    }

    #[test]
    fn the_keyword_colour_follows_the_accent() {
        let themes = builtin_themes();
        let mut theme = (*themes[0]).clone();
        let before = SyntaxColors::for_theme(&theme).keyword;
        theme.colors.accent = Hsla {
            h: (theme.colors.accent.h + 0.5) % 1.0,
            ..theme.colors.accent
        };
        assert_ne!(SyntaxColors::for_theme(&theme).keyword, before);
    }
}
