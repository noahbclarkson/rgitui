//! The diff settings as the viewer applies them: what prepared rows are made
//! from apart from the diff itself, and the View popover in the header that
//! changes them.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use gpui::{App, BorrowAppContext, HighlightStyle, Hsla};
use rgitui_settings::{DiffSettings, SettingsState, WordDiff};
use rgitui_theme::ActiveTheme;

use crate::highlight::SyntaxStyle;
use crate::look::TextLook;

/// Everything prepared rows are made from apart from the diff: the colours of
/// code and of changed words, how finely changed words are found, and how
/// lines are drawn. Rows prepared under one style are never shown under
/// another; [`RowStyle::key`] tells them apart in every cache.
#[derive(Clone, Debug)]
pub(crate) struct RowStyle {
    pub syntax: Arc<SyntaxStyle>,
    pub word_diff: WordDiff,
    pub added_word_bg: HighlightStyle,
    pub deleted_word_bg: HighlightStyle,
    pub look: TextLook,
    key: u64,
}

impl RowStyle {
    pub fn new(
        syntax: Arc<SyntaxStyle>,
        word_diff: WordDiff,
        added_word_bg: HighlightStyle,
        deleted_word_bg: HighlightStyle,
        look: TextLook,
    ) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        syntax.key().hash(&mut hasher);
        word_diff.hash(&mut hasher);
        added_word_bg.hash(&mut hasher);
        deleted_word_bg.hash(&mut hasher);
        look.hash(&mut hasher);
        Self {
            syntax,
            word_diff,
            added_word_bg,
            deleted_word_bg,
            look,
            key: hasher.finish(),
        }
    }

    /// The style the UI theme and the diff settings ask for now.
    pub fn current(cx: &App) -> Self {
        let theme = cx.theme();
        let colors = &theme.colors;
        let diff = &cx.global::<SettingsState>().settings().diff;
        Self::new(
            Arc::new(SyntaxStyle::for_setting(&diff.syntax_theme, theme)),
            diff.word_diff,
            word_background(colors.vc_added),
            word_background(colors.vc_deleted),
            text_look(diff, colors.text_placeholder),
        )
    }

    /// Identifies everything the style colours and draws with.
    pub fn key(&self) -> u64 {
        self.key
    }
}

/// Change the diff settings and save them. Every open diff viewer observes
/// the settings and follows, as does the Settings page.
pub(crate) fn update_diff_settings(cx: &mut App, change: impl FnOnce(&mut DiffSettings)) {
    cx.update_global::<SettingsState, _>(|state, _| {
        change(&mut state.settings_mut().diff);
        if let Err(error) = state.save() {
            log::warn!("diff: could not save the diff settings: {error}");
        }
    });
}

/// The background under a changed word, in the colour of its side.
fn word_background(color: Hsla) -> HighlightStyle {
    HighlightStyle {
        background_color: Some(Hsla { a: 0.25, ..color }),
        ..HighlightStyle::default()
    }
}

/// How `settings` draw lines, with whitespace marks in `marker`.
pub(crate) fn text_look(settings: &DiffSettings, marker: Hsla) -> TextLook {
    TextLook {
        tab_width: settings.tab_width.columns(),
        whitespace: settings.show_whitespace,
        marker: HighlightStyle {
            color: Some(marker),
            ..HighlightStyle::default()
        },
    }
}

#[cfg(test)]
impl RowStyle {
    /// The style of a dark UI theme with the default diff settings.
    pub fn for_tests() -> Self {
        let theme = rgitui_theme::builtin_themes()
            .into_iter()
            .next()
            .expect("a built-in theme");
        let colors = &theme.colors;
        let settings = DiffSettings::default();
        Self::new(
            Arc::new(SyntaxStyle::for_setting(&settings.syntax_theme, &theme)),
            settings.word_diff,
            word_background(colors.vc_added),
            word_background(colors.vc_deleted),
            text_look(&settings, colors.text_placeholder),
        )
    }

    /// This style drawing lines as `look` does.
    pub fn with_look(self, look: TextLook) -> Self {
        Self::new(
            self.syntax,
            self.word_diff,
            self.added_word_bg,
            self.deleted_word_bg,
            look,
        )
    }

    /// This style marking changes inside lines as `word_diff` says.
    pub fn with_word_diff(self, word_diff: WordDiff) -> Self {
        Self::new(
            self.syntax,
            word_diff,
            self.added_word_bg,
            self.deleted_word_bg,
            self.look,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_settings::WhitespaceDisplay;

    #[test]
    fn every_part_of_the_style_is_in_its_key() {
        let base = RowStyle::for_tests();
        let wider_tabs = base.clone().with_look(TextLook {
            tab_width: 8,
            ..base.look
        });
        assert_ne!(wider_tabs.key(), base.key());
        let marked = base.clone().with_look(TextLook {
            whitespace: WhitespaceDisplay::All,
            ..base.look
        });
        assert_ne!(marked.key(), base.key());
        let by_char = base.clone().with_word_diff(WordDiff::Characters);
        assert_ne!(by_char.key(), base.key());
        assert_eq!(
            RowStyle::for_tests().key(),
            base.key(),
            "the same style, the same key"
        );
    }
}
