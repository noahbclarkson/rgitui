//! The Editor & Diff page of the settings window: how diffs are laid out,
//! drawn and computed, and the colours code is drawn in.
//!
//! Every control writes its setting at once. Open diffs follow the settings,
//! and so does the View popover in the diff's header, which changes the same
//! settings; this page reads them as they are each time it is drawn, so a
//! change made there shows here too.

use gpui::prelude::*;
use gpui::{div, px, App, BorrowAppContext, ClickEvent, Context, Entity, FontWeight, SharedString};
use rgitui_i18n::t;
use rgitui_settings::{
    AppSettings, ContextLines, DiffAlgorithm, DiffSettings, DiffViewMode, IgnoreWhitespace,
    SettingsState, TabWidth, WhitespaceDisplay, WordDiff, AUTO_SYNTAX_THEME,
};
use rgitui_theme::{Color, StyledExt};
use rgitui_ui::{CheckState, Checkbox, Label, LabelSize, Select, SelectEvent, SelectOption};

use super::view::SettingsView;

/// The page's own controls.
pub(super) struct DiffPageState {
    syntax_theme_select: Entity<Select>,
}

/// Change the diff settings and save them.
fn update_diff(cx: &mut App, change: impl FnOnce(&mut DiffSettings)) {
    cx.update_global::<SettingsState, _>(|state, _| {
        change(&mut state.settings_mut().diff);
        if let Err(error) = state.save() {
            log::error!("Failed to save settings: {error}");
        }
    });
}

/// The value the syntax theme picker shows for the stored `setting`: a
/// bundled theme by name, or else Auto.
fn syntax_theme_choice(setting: &str, names: &[&str]) -> SharedString {
    if names.contains(&setting) {
        SharedString::from(setting.to_string())
    } else {
        AUTO_SYNTAX_THEME.into()
    }
}

impl DiffPageState {
    pub(super) fn new(settings: &AppSettings, cx: &mut Context<SettingsView>) -> Self {
        let syntax_theme_select = cx.new(|cx| {
            let mut select = Select::new("syntax-theme-select", cx);
            select.set_full_width(true, cx);
            select
        });
        Self::fill_syntax_themes(&syntax_theme_select, &settings.diff.syntax_theme, cx);
        cx.subscribe(
            &syntax_theme_select,
            |_: &mut SettingsView, _, event: &SelectEvent, cx| {
                if let SelectEvent::Changed(id) = event {
                    let theme = id.to_string();
                    update_diff(cx, move |diff| diff.syntax_theme = theme);
                    cx.notify();
                }
            },
        )
        .detach();
        // The Auto choice is a sentence, kept in the picker: a new language
        // writes it again.
        cx.observe_global::<rgitui_i18n::ActiveLanguage>(|this: &mut SettingsView, cx| {
            let setting = cx
                .global::<SettingsState>()
                .settings()
                .diff
                .syntax_theme
                .clone();
            let select = this.diff_page.syntax_theme_select.clone();
            Self::fill_syntax_themes(&select, &setting, cx);
        })
        .detach();
        Self {
            syntax_theme_select,
        }
    }

    /// Offer Auto and every bundled theme, with `setting` chosen.
    fn fill_syntax_themes(select: &Entity<Select>, setting: &str, cx: &mut Context<SettingsView>) {
        let names = rgitui_diff::syntax_theme_names();
        let mut options = vec![SelectOption::new(
            AUTO_SYNTAX_THEME,
            t!("settings.editor.syntax_theme.auto"),
        )];
        options.extend(names.iter().map(|name| SelectOption::new(*name, *name)));
        let chosen = syntax_theme_choice(setting, &names);
        select.update(cx, |select, cx| {
            select.set_options(options, cx);
            select.set_selected(Some(chosen), cx);
        });
    }
}

impl SettingsView {
    /// A setting turned on and off by a checkbox at the end of its row.
    fn diff_toggle_row(
        id: &'static str,
        title: SharedString,
        description: SharedString,
        on: bool,
        toggle: fn(&mut DiffSettings),
    ) -> impl IntoElement {
        div()
            .h_flex()
            .w_full()
            .items_center()
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        Label::new(title)
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(description)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .child(
                Checkbox::new(
                    id,
                    if on {
                        CheckState::Checked
                    } else {
                        CheckState::Unchecked
                    },
                )
                .on_click(move |_: &ClickEvent, _, cx| update_diff(cx, toggle)),
            )
    }

    /// A setting chosen from a row of pills, under its title and description.
    fn diff_choice_row<T: Copy + PartialEq + 'static>(
        &self,
        id: &str,
        (title, description): (SharedString, SharedString),
        choices: &[(T, SharedString)],
        current: T,
        set: fn(&mut DiffSettings, T),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .v_flex()
            .gap(px(8.))
            .child(Self::setting_label(title, description))
            .child(self.pill_group(
                id,
                choices,
                current,
                move |_, value, cx| update_diff(cx, |diff| set(diff, value)),
                cx,
            ))
    }

    pub(super) fn render_diff_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let diff = cx.global::<SettingsState>().settings().diff.clone();
        let digits = |n: usize| SharedString::from(n.to_string());

        let layout_card = Self::setting_card(cx)
            .child(self.diff_choice_row(
                "diff-view-mode",
                (
                    t!("settings.diff_mode.title"),
                    t!("settings.diff_mode.description"),
                ),
                &[
                    (DiffViewMode::Unified, t!("settings.diff_mode.unified")),
                    (
                        DiffViewMode::SideBySide,
                        t!("settings.diff_mode.side_by_side"),
                    ),
                ],
                diff.view_mode,
                |diff, value| diff.view_mode = value,
                cx,
            ))
            .child(Self::section_divider(cx))
            .child(Self::diff_toggle_row(
                "diff-wrap-lines-toggle",
                t!("settings.wrap_lines.title"),
                t!("settings.wrap_lines.description"),
                diff.wrap_lines,
                |diff| diff.wrap_lines = !diff.wrap_lines,
            ))
            .child(Self::diff_toggle_row(
                "diff-wrap-lines-split-toggle",
                t!("settings.wrap_lines_in_split.title"),
                t!("settings.wrap_lines_in_split.description"),
                diff.wrap_lines_in_split,
                |diff| diff.wrap_lines_in_split = !diff.wrap_lines_in_split,
            ))
            .child(Self::diff_toggle_row(
                "show-line-numbers-toggle",
                t!("settings.show_line_numbers.title"),
                t!("settings.show_line_numbers.description"),
                diff.show_line_numbers,
                |diff| diff.show_line_numbers = !diff.show_line_numbers,
            ));

        let text_card = Self::setting_card(cx)
            .child(self.diff_choice_row(
                "diff-show-whitespace",
                (
                    t!("settings.editor.whitespace.title"),
                    t!("settings.editor.whitespace.description"),
                ),
                &[
                    (WhitespaceDisplay::Off, t!("diff.view.whitespace.off")),
                    (
                        WhitespaceDisplay::Trailing,
                        t!("diff.view.whitespace.trailing"),
                    ),
                    (WhitespaceDisplay::All, t!("diff.view.whitespace.all")),
                ],
                diff.show_whitespace,
                |diff, value| diff.show_whitespace = value,
                cx,
            ))
            .child(Self::section_divider(cx))
            .child(self.diff_choice_row(
                "diff-tab-width",
                (
                    t!("settings.editor.tab_width.title"),
                    t!("settings.editor.tab_width.description"),
                ),
                &TabWidth::ALL.map(|width| (width, digits(width.columns()))),
                diff.tab_width,
                |diff, value| diff.tab_width = value,
                cx,
            ))
            .child(Self::section_divider(cx))
            .child(self.diff_choice_row(
                "diff-word-diff",
                (
                    t!("settings.editor.word_diff.title"),
                    t!("settings.editor.word_diff.description"),
                ),
                &[
                    (WordDiff::Off, t!("diff.view.word_diff.off")),
                    (WordDiff::Words, t!("diff.view.word_diff.words")),
                    (WordDiff::Characters, t!("diff.view.word_diff.characters")),
                ],
                diff.word_diff,
                |diff, value| diff.word_diff = value,
                cx,
            ));

        let context_choices = ContextLines::ALL.map(|lines| {
            let label = match lines.lines() {
                Some(count) => digits(count as usize),
                None => t!("diff.view.context.whole_file"),
            };
            (lines, label)
        });
        let compute_card = Self::setting_card(cx)
            .child(self.diff_choice_row(
                "diff-ignore-whitespace",
                (
                    t!("settings.editor.ignore_whitespace.title"),
                    t!("settings.editor.ignore_whitespace.description"),
                ),
                &[
                    (
                        IgnoreWhitespace::None,
                        t!("diff.view.ignore_whitespace.none"),
                    ),
                    (
                        IgnoreWhitespace::AtEndOfLine,
                        t!("diff.view.ignore_whitespace.at_eol"),
                    ),
                    (
                        IgnoreWhitespace::Amount,
                        t!("diff.view.ignore_whitespace.amount"),
                    ),
                    (IgnoreWhitespace::All, t!("diff.view.ignore_whitespace.all")),
                ],
                diff.ignore_whitespace,
                |diff, value| diff.ignore_whitespace = value,
                cx,
            ))
            .child(Self::section_divider(cx))
            .child(self.diff_choice_row(
                "diff-context-lines",
                (
                    t!("settings.editor.context_lines.title"),
                    t!("settings.editor.context_lines.description"),
                ),
                &context_choices,
                diff.context_lines,
                |diff, value| diff.context_lines = value,
                cx,
            ))
            .child(Self::section_divider(cx))
            .child(self.diff_choice_row(
                "diff-algorithm",
                (
                    t!("settings.editor.algorithm.title"),
                    t!("settings.editor.algorithm.description"),
                ),
                &[
                    (DiffAlgorithm::Default, t!("diff.view.algorithm.default")),
                    (DiffAlgorithm::Patience, t!("diff.view.algorithm.patience")),
                    (DiffAlgorithm::Minimal, t!("diff.view.algorithm.minimal")),
                ],
                diff.algorithm,
                |diff, value| diff.algorithm = value,
                cx,
            ));

        let colours_card = Self::setting_card(cx).child(
            div()
                .v_flex()
                .gap(px(8.))
                .child(Self::setting_label(
                    t!("settings.editor.syntax_theme.title"),
                    t!("settings.editor.syntax_theme.description"),
                ))
                .child(self.diff_page.syntax_theme_select.clone()),
        );

        div()
            .v_flex()
            .w_full()
            .gap(px(16.))
            .child(layout_card)
            .child(text_card)
            .child(compute_card)
            .child(colours_card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picker_shows_a_known_theme_by_name_and_anything_else_as_auto() {
        let names = ["Nord", "Dracula"];
        assert_eq!(syntax_theme_choice("Nord", &names).as_ref(), "Nord");
        assert_eq!(
            syntax_theme_choice("a theme since removed", &names).as_ref(),
            AUTO_SYNTAX_THEME
        );
        assert_eq!(
            syntax_theme_choice(AUTO_SYNTAX_THEME, &names).as_ref(),
            AUTO_SYNTAX_THEME
        );
    }
}
