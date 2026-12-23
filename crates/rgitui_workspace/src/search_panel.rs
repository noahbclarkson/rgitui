//! Global content search panel — Ctrl+Shift+F to open.

use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, uniform_list, App, ClickEvent, Context, ElementId, Entity, EventEmitter, FocusHandle,
    HighlightStyle, ListSizingBehavior, Render, ScrollStrategy, SharedString, StyledText,
    UniformListScrollHandle, Window,
};
use regex::{Regex, RegexBuilder};
use rgitui_git::{SearchOptions, SearchResult, SearchResults};
use rgitui_i18n::{key, t, tp};
use rgitui_theme::{rems_from_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, EmptyState, Icon, IconName, IconSize, Label, LabelSize,
    Scrollbar, Spinner, TextInput, TextInputEvent, Tooltip,
};

use crate::keymap;
use crate::CommandId;

const SEARCH_ROW_HEIGHT: f32 = 24.0;
/// How long typing has to pause before the query is searched for. Each search
/// is a `git grep` over the whole checkout.
const SEARCH_SETTLE: std::time::Duration = std::time::Duration::from_millis(250);
/// The shortest query searched for without Enter: one letter matches nearly
/// every line there is.
const MIN_TYPED_QUERY: usize = 2;
/// The most of a matching line shown in a result row. A minified file can put
/// tens of kilobytes on one line, and shaping all of it for a row that shows a
/// few hundred characters is wasted work.
const EXCERPT_MAX_BYTES: usize = 400;
/// How much text to keep in front of the first match when the line is cut,
/// so the match lands near the start of the row instead of off its end.
const EXCERPT_LEAD_BYTES: usize = 32;

/// Events emitted by the global search view.
#[derive(Debug, Clone)]
pub enum GlobalSearchViewEvent {
    /// Search for this query.
    SearchSubmit {
        query: String,
        options: SearchOptions,
        generation: u64,
    },
    /// User opened a search result.
    ResultSelected {
        path: String,
        line_number: usize,
    },
    Dismissed,
}

/// One row of the result list: a file heading its matches, or one match.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SearchRow {
    File {
        name: SharedString,
        directory: SharedString,
        matches: usize,
    },
    /// Index into the result list.
    Match(usize),
}

/// Results grouped under one heading row per file, in the order `git grep`
/// reported them (which already groups a file's matches together), plus the
/// row each result landed on.
fn group_results(results: &[SearchResult]) -> (Vec<SearchRow>, Vec<usize>) {
    let mut rows = Vec::with_capacity(results.len() + results.len() / 4 + 1);
    let mut result_rows = Vec::with_capacity(results.len());
    let mut current_file: Option<(usize, &std::path::Path)> = None;
    for (ix, result) in results.iter().enumerate() {
        let same_file = current_file.is_some_and(|(_, path)| path == result.path.as_path());
        if !same_file {
            let path = result.path.to_string_lossy();
            let (name, directory) = match path.rfind(['/', '\\']) {
                Some(split) => (&path[split + 1..], &path[..split]),
                None => (&path[..], ""),
            };
            rows.push(SearchRow::File {
                name: name.to_string().into(),
                directory: directory.to_string().into(),
                matches: 0,
            });
            current_file = Some((rows.len() - 1, result.path.as_path()));
        }
        if let Some((header, _)) = current_file {
            if let SearchRow::File { matches, .. } = &mut rows[header] {
                *matches += 1;
            }
        }
        result_rows.push(rows.len());
        rows.push(SearchRow::Match(ix));
    }
    (rows, result_rows)
}

/// A matcher for the occurrences `git grep` finds with `query`, for marking
/// them in the results. `None` for an expression git reads and this does not;
/// the results are then listed without marks.
fn occurrences(query: &str, options: SearchOptions) -> Option<Regex> {
    let mut pattern = if options.regex {
        format!("(?:{query})")
    } else {
        regex::escape(query)
    };
    if options.whole_word {
        // Not `\b`, which asks for a word character on its inner side: git
        // finds `(x)` as a word too.
        pattern = format!(r"\b{{start-half}}{pattern}\b{{end-half}}");
    }
    RegexBuilder::new(&pattern)
        .case_insensitive(options.ignores_case(query))
        .build()
        .ok()
}

/// The part of `content` to show for a match and the byte ranges of the
/// matches within it. Leading indentation is dropped, and a line too long to
/// show is cut so the first match stays in view.
fn match_excerpt(content: &str, matcher: Option<&Regex>) -> (String, Vec<Range<usize>>) {
    let trimmed = content.trim_start();
    let mut start = 0;
    if trimmed.len() > EXCERPT_MAX_BYTES {
        if let Some(found) = matcher.and_then(|matcher| matcher.find(trimmed)) {
            start = trimmed.floor_char_boundary(found.start().saturating_sub(EXCERPT_LEAD_BYTES));
        }
    }
    let end = trimmed.floor_char_boundary(start + EXCERPT_MAX_BYTES);
    let prefix = if start > 0 { "…" } else { "" };
    let suffix = if end < trimmed.len() { "…" } else { "" };
    let shown = &trimmed[start..end];
    let ranges = matcher
        .into_iter()
        .flat_map(|matcher| matcher.find_iter(shown))
        .filter(|found| !found.is_empty())
        .map(|found| found.start() + prefix.len()..found.end() + prefix.len())
        .collect();
    (format!("{prefix}{shown}{suffix}"), ranges)
}

/// Global content search panel.
pub struct GlobalSearchView {
    /// Search query.
    query: String,
    /// The query the results on screen answer, kept apart from `query` so
    /// highlighting never uses text typed after the search ran.
    searched_query: String,
    options: SearchOptions,
    /// Finds the matches within the results on screen.
    matcher: Option<Regex>,
    /// The search waiting for typing to pause.
    pending_search: Option<gpui::Task<()>>,
    /// All results from the last search.
    results: Arc<Vec<SearchResult>>,
    /// The results grouped by file for display.
    rows: Arc<Vec<SearchRow>>,
    /// The row each result is shown on.
    result_rows: Vec<usize>,
    /// Number of files the results span.
    file_count: usize,
    /// Whether the search stopped at its match limit.
    truncated: bool,
    /// How many files have more matches than the list shows for them.
    capped_files: usize,
    /// The highlighted result, as an index into `results`.
    highlighted_result: Option<usize>,
    /// Whether a search is currently in-flight.
    loading: bool,
    /// Error message if the last search failed.
    error: Option<String>,
    scroll_handle: UniformListScrollHandle,
    /// Focus handle for keyboard navigation.
    focus_handle: FocusHandle,
    /// Text input entity for the query field.
    query_input: Entity<TextInput>,
    /// Whether the panel is visible.
    visible: bool,
    /// Invalidates stale async completions after a new query, clear, or hide.
    search_generation: u64,
}

fn request_is_current(current: u64, completed: u64) -> bool {
    current == completed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchContentState {
    Error,
    Prompt,
    Searching,
    NoResults,
    Results,
}

/// `answered` says that the results on hand, or their absence, are those of
/// `query`.
fn search_content_state(
    query: &str,
    answered: bool,
    loading: bool,
    has_error: bool,
    result_count: usize,
) -> SearchContentState {
    if has_error {
        SearchContentState::Error
    } else if result_count > 0 {
        SearchContentState::Results
    } else if loading {
        SearchContentState::Searching
    } else if query.is_empty() || !answered {
        SearchContentState::Prompt
    } else {
        SearchContentState::NoResults
    }
}

impl EventEmitter<GlobalSearchViewEvent> for GlobalSearchView {}

impl GlobalSearchView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let query_input = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("search.placeholder"));
            // The shared filter-field rule: the first Escape clears a query,
            // the second closes the panel.
            ti.set_clear_on_escape(true);
            ti.set_clearable(true);
            ti
        });

        let focus_handle = cx.focus_handle();

        cx.subscribe(
            &query_input,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed(text) => {
                    this.query = text.clone();
                    this.query_changed(cx);
                }
                TextInputEvent::Submit => {
                    this.search(cx);
                    cx.stop_propagation();
                }
                TextInputEvent::Blurred => {}
            },
        )
        .detach();

        Self {
            query: String::new(),
            searched_query: String::new(),
            options: SearchOptions::default(),
            matcher: None,
            pending_search: None,
            results: Arc::new(Vec::new()),
            rows: Arc::new(Vec::new()),
            result_rows: Vec::new(),
            file_count: 0,
            truncated: false,
            capped_files: 0,
            highlighted_result: None,
            loading: false,
            error: None,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle,
            query_input,
            visible: false,
            search_generation: 0,
        }
    }

    /// Search for the query once typing pauses. The results of the last search
    /// stay up until those of the next arrive, so the list does not blink with
    /// every key.
    fn query_changed(&mut self, cx: &mut Context<Self>) {
        self.search_generation = self.search_generation.wrapping_add(1);
        self.loading = false;
        self.error = None;
        // Enter now means this query, not a row found for the last one.
        self.highlighted_result = None;
        let length = self.query.trim().chars().count();
        if length == 0 {
            self.reset_results();
            self.searched_query.clear();
        }
        self.pending_search = (length >= MIN_TYPED_QUERY).then(|| {
            cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
                cx.background_executor().timer(SEARCH_SETTLE).await;
                this.update(cx, |this, cx| this.search(cx)).ok();
            })
        });
        cx.notify();
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        self.pending_search = None;
        if self.query.trim().is_empty() {
            return;
        }
        self.search_generation = self.search_generation.wrapping_add(1);
        self.loading = true;
        self.error = None;
        cx.emit(GlobalSearchViewEvent::SearchSubmit {
            query: self.query.clone(),
            options: self.options,
            generation: self.search_generation,
        });
        cx.notify();
    }

    /// Change how the query is matched, and search again.
    fn set_options(&mut self, options: SearchOptions, cx: &mut Context<Self>) {
        self.options = options;
        self.search(cx);
        cx.notify();
    }

    /// Another checkout came into view: what was found is not in it.
    pub fn checkout_changed(&mut self, cx: &mut Context<Self>) {
        if !self.searched_query.is_empty() && self.query == self.searched_query {
            self.search(cx);
        }
    }

    fn reset_results(&mut self) {
        self.results = Arc::new(Vec::new());
        self.rows = Arc::new(Vec::new());
        self.result_rows.clear();
        self.file_count = 0;
        self.truncated = false;
        self.capped_files = 0;
        self.highlighted_result = None;
        self.matcher = None;
    }

    /// Show the search panel and focus the input.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_without_focus(cx);
        self.focus_handle.focus(window, cx);
        self.query_input.update(cx, |ti, cx| ti.focus(window, cx));
        cx.notify();
    }

    /// Show the panel when no `Window` is available (for example, when invoked
    /// through the command palette). The user can then focus the
    /// already-visible input normally.
    ///
    /// The last query and its results are kept: opening a result hides the
    /// panel, and coming back to it should continue down the same list rather
    /// than start over.
    pub fn show_without_focus(&mut self, cx: &mut Context<Self>) {
        self.visible = true;
        cx.notify();
    }

    /// Hide the search panel.
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.pending_search = None;
        if self.loading {
            // The search still running is abandoned; its results would arrive
            // for a panel that no longer shows a search in progress.
            self.search_generation = self.search_generation.wrapping_add(1);
            self.loading = false;
        }
        cx.notify();
    }

    /// Whether the search panel is currently visible.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Toggle the search panel visibility.
    pub fn toggle_visible(&mut self, cx: &mut Context<Self>) {
        if self.visible {
            self.hide(cx);
        } else {
            self.show_without_focus(cx);
        }
    }

    /// Focus the search input when the panel opens.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        self.query_input.update(cx, |ti, cx| ti.focus(window, cx));
        cx.notify();
    }

    /// Set the results from a completed search.
    pub fn set_results(&mut self, generation: u64, found: SearchResults, cx: &mut Context<Self>) {
        if !request_is_current(self.search_generation, generation) {
            return;
        }
        let SearchResults {
            matches: results,
            truncated,
            capped_files,
        } = found;
        self.searched_query = self.query.clone();
        self.matcher = occurrences(&self.query, self.options);
        self.truncated = truncated;
        self.capped_files = capped_files;
        let (rows, result_rows) = group_results(&results);
        self.file_count = rows.len() - result_rows.len();
        self.rows = Arc::new(rows);
        self.result_rows = result_rows;
        self.results = Arc::new(results);
        self.loading = false;
        self.error = None;
        self.highlighted_result = None;
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// Set an error from a failed search.
    pub fn set_error(&mut self, generation: u64, error: String, cx: &mut Context<Self>) {
        if !request_is_current(self.search_generation, generation) {
            return;
        }
        self.reset_results();
        self.searched_query = self.query.clone();
        self.error = Some(error);
        self.loading = false;
        cx.notify();
    }

    /// Clear results and reset state.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.search_generation = self.search_generation.wrapping_add(1);
        self.reset_results();
        self.pending_search = None;
        self.query.clear();
        self.searched_query.clear();
        self.query_input.update(cx, |input, cx| input.clear(cx));
        self.loading = false;
        self.error = None;
        cx.notify();
    }

    /// Returns true if this view has keyboard focus.
    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    #[cfg(test)]
    pub(crate) fn result_count(&self) -> usize {
        self.results.len()
    }

    /// Highlight result `index` and open it.
    fn open_result(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(result) = self.results.get(index) else {
            return;
        };
        self.highlighted_result = Some(index);
        cx.emit(GlobalSearchViewEvent::ResultSelected {
            path: result.path.to_string_lossy().to_string(),
            line_number: result.line_number,
        });
        cx.notify();
    }

    /// Runs a keyboard command scoped to the shared `List` group.
    ///
    /// Enter opens the highlighted match; with nothing highlighted it is
    /// propagated so the query field's own submission runs the search.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        let count = self.results.len();

        match cmd {
            CommandId::Cancel => cx.emit(GlobalSearchViewEvent::Dismissed),
            CommandId::Confirm => match self.highlighted_result {
                Some(index) if index < count => self.open_result(index, cx),
                _ => cx.propagate(),
            },
            _ if count == 0 => {}
            CommandId::SelectNext => {
                let next = self
                    .highlighted_result
                    .map_or(0, |ix| (ix + 1).min(count - 1));
                self.highlight_result(next, cx);
            }
            CommandId::SelectPrev => {
                let prev = self.highlighted_result.map_or(0, |ix| ix.saturating_sub(1));
                self.highlight_result(prev, cx);
            }
            CommandId::SelectFirst => self.highlight_result(0, cx),
            CommandId::SelectLast => self.highlight_result(count - 1, cx),
            // A command this view does not own falls through to the next handler
            // out, and finally to the focused text field.
            _ => cx.propagate(),
        }
    }

    /// Moves the keyboard highlight and scrolls its row into view. The first
    /// result scrolls to the very top, so its file's heading shows with it.
    fn highlight_result(&mut self, index: usize, cx: &mut Context<Self>) {
        self.highlighted_result = Some(index);
        if index == 0 {
            self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        } else if let Some(&row) = self.result_rows.get(index) {
            self.scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }
}

impl Render for GlobalSearchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("global-search-view").into_any_element();
        }

        let colors = cx.colors();
        let content_state = search_content_state(
            &self.query,
            self.searched_query == self.query,
            self.loading || self.pending_search.is_some(),
            self.error.is_some(),
            self.results.len(),
        );

        let root = div()
            .id("global-search-view")
            .v_flex()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .bg(colors.editor_background)
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "SearchPanel List",
                    &["Menu"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .child(self.render_toolbar(content_state, cx));

        if content_state == SearchContentState::Results {
            root.child(self.render_results(cx)).into_any_element()
        } else {
            root.child(self.render_status_content(content_state))
                .into_any_element()
        }
    }
}

impl GlobalSearchView {
    fn render_toolbar(
        &self,
        content_state: SearchContentState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.colors();

        let summary = match content_state {
            SearchContentState::Results => div()
                .h_flex()
                .flex_shrink_0()
                .gap_2()
                .child(
                    Label::new(tp!("search.results", self.results.len()))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .child(
                    Label::new(tp!("search.files", self.file_count))
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                )
                .when(self.truncated, |summary| {
                    summary.child(
                        Label::new(tp!("search.truncated", self.results.len()))
                            .size(LabelSize::XSmall)
                            .color(Color::Warning),
                    )
                })
                .when(self.capped_files > 0, |summary| {
                    summary.child(
                        Label::new(tp!("search.capped_files", self.capped_files))
                            .size(LabelSize::XSmall)
                            .color(Color::Warning),
                    )
                }),
            _ => div(),
        };
        let options = self.options;
        let toggle = |id: &'static str,
                      label: &'static str,
                      tooltip: SharedString,
                      on: bool,
                      changed: SearchOptions| {
            Button::new(id, label)
                .size(ButtonSize::Compact)
                .style(ButtonStyle::Subtle)
                .selected(on)
                .color(if on { Color::Accent } else { Color::Muted })
                .tooltip(tooltip)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_options(changed, cx);
                }))
        };
        let toggles = div()
            .h_flex()
            .flex_shrink_0()
            .gap_px()
            .child(toggle(
                "search-match-case",
                "Aa",
                t!("search.match_case"),
                options.match_case,
                SearchOptions {
                    match_case: !options.match_case,
                    ..options
                },
            ))
            .child(toggle(
                "search-whole-word",
                "“ab”",
                t!("search.whole_word"),
                options.whole_word,
                SearchOptions {
                    whole_word: !options.whole_word,
                    ..options
                },
            ))
            .child(toggle(
                "search-regex",
                ".*",
                t!("search.regex"),
                options.regex,
                SearchOptions {
                    regex: !options.regex,
                    ..options
                },
            ));
        // Beside results that are still those of the last query; with none
        // the body says it.
        let working = self.loading && content_state == SearchContentState::Results;

        div()
            .id("global-search-toolbar")
            .h_flex()
            .flex_shrink_0()
            .px_2()
            .py_1()
            .gap_2()
            .bg(colors.toolbar_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                Icon::new(IconName::Search)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(div().flex_1().min_w_0().child(self.query_input.clone()))
            .child(toggles)
            .when(working, |bar| bar.child(Spinner::new()))
            .child(summary)
    }

    /// Why the search failed, with what the reader can do about it.
    fn render_error(&self) -> impl IntoElement {
        let error = self.error.clone().unwrap_or_default();
        EmptyState::new(if self.options.regex {
            t!("search.failed.regex")
        } else {
            t!("search.failed")
        })
        .icon(IconName::XCircle)
        .description(error)
    }

    fn render_status_content(&self, content_state: SearchContentState) -> impl IntoElement {
        let content = match content_state {
            SearchContentState::Error => self.render_error().into_any_element(),
            SearchContentState::Searching => Spinner::new()
                .label(t!("search.searching"))
                .into_any_element(),
            SearchContentState::NoResults => {
                EmptyState::new(t!("search.no_results", query = self.searched_query.clone()))
                    .into_any_element()
            }
            SearchContentState::Prompt | SearchContentState::Results => {
                EmptyState::new(t!("search.empty"))
                    .description(t!("search.hint"))
                    .into_any_element()
            }
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .text_center()
            .child(content)
    }

    fn render_results(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors();
        let results = self.results.clone();
        let rows = self.rows.clone();
        let highlighted_row = self
            .highlighted_result
            .and_then(|index| self.result_rows.get(index).copied());
        let text_color = colors.text;
        let line_number_color = colors.text_placeholder;
        let hover_bg = colors.ghost_element_hover;
        let selected_bg = colors.ghost_element_selected;
        let match_bg = gpui::Hsla {
            a: 0.25,
            ..colors.text_accent
        };
        let matcher = self.matcher.clone();
        let line_number_width = results
            .iter()
            .map(|result| result.line_number)
            .max()
            .map_or(1, |max| max.to_string().len());
        let view = cx.entity().downgrade();

        let list = uniform_list(
            "global-search-results",
            rows.len(),
            move |range: Range<usize>, window: &mut Window, cx: &mut App| {
                let row_height = crate::row_height::code_row_height(
                    SEARCH_ROW_HEIGHT,
                    window.rem_size(),
                    cx.typography().code_scale(),
                );
                range
                    .map(|row_ix| match &rows[row_ix] {
                        SearchRow::File {
                            name,
                            directory,
                            matches,
                        } => div()
                            .id(ElementId::NamedInteger("search-file".into(), row_ix as u64))
                            .h_flex()
                            .w_full()
                            .h(row_height)
                            .pl_2()
                            // Clear of the scrollbar over the rows' edge.
                            .pr_4()
                            .gap_1p5()
                            .tooltip(Tooltip::text(if directory.is_empty() {
                                name.clone()
                            } else {
                                SharedString::from(format!("{directory}/{name}"))
                            }))
                            .child(
                                Icon::new(IconName::File)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .child(Label::new(name.clone()).size(LabelSize::Small)),
                            )
                            .child(
                                div().min_w_0().child(
                                    Label::new(directory.clone())
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                            )
                            .child(div().flex_1())
                            .child(
                                Label::new(SharedString::from(matches.to_string()))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Placeholder),
                            )
                            .into_any_element(),
                        SearchRow::Match(result_ix) => {
                            let result_ix = *result_ix;
                            let result = &results[result_ix];
                            let (excerpt, ranges) =
                                match_excerpt(&result.content, matcher.as_ref());
                            let highlights = ranges.into_iter().map(|range| {
                                (
                                    range,
                                    HighlightStyle {
                                        background_color: Some(match_bg),
                                        ..Default::default()
                                    },
                                )
                            });
                            let mut text_style = window.text_style();
                            text_style.color = text_color;
                            let code_font = cx.typography().code_font();
                            text_style.font_family = code_font.family.clone();
                            text_style.font_features = code_font.features.clone();
                            text_style.font_fallbacks = code_font.fallbacks.clone();
                            let content = StyledText::new(excerpt)
                                .with_default_highlights(&text_style, highlights);
                            let line_number = format!(
                                "{:>width$}",
                                result.line_number,
                                width = line_number_width
                            );
                            let view = view.clone();
                            div()
                                .id(ElementId::NamedInteger(
                                    "search-match".into(),
                                    row_ix as u64,
                                ))
                                .h_flex()
                                .w_full()
                                .h(row_height)
                                // Indented under the file's name, past its icon.
                                .pl(rems_from_px(26.))
                                .pr_2()
                                .gap_2()
                                .cursor_pointer()
                                .when(highlighted_row == Some(row_ix), |row| row.bg(selected_bg))
                                .hover(move |style| style.bg(hover_bg))
                                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    view.update(cx, |this, cx| this.open_result(result_ix, cx))
                                        .ok();
                                })
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .code_text(cx)
                                        .text_color(line_number_color)
                                        .child(SharedString::from(line_number)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .code_text(cx)
                                        .child(content),
                                )
                                .into_any_element()
                        }
                    })
                    .collect()
            },
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .flex_grow(1.0)
        .track_scroll(&self.scroll_handle);

        div().v_flex().flex_1().min_h_0().py_1().child(list).child(
            Scrollbar::vertical("search-results-scrollbar", self.scroll_handle.clone()).overlay(),
        )
    }
}

/// The global search view's share of the heap census.
///
/// `git grep` over a large repository returns tens of thousands of matches and
/// every one of them arrives with its own path and matched line as owned
/// strings. The result set is retained until the next search or a clear, which
/// makes this the one node here that can outweigh the repository snapshot.
#[cfg(feature = "perf")]
impl GlobalSearchView {
    /// Records the retained result set and the current query.
    pub(crate) fn census(&self, census: &mut rgitui_perf::Census) -> usize {
        census.enter("results", &self.results) + census.enter("query", &self.query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn search_result(path: &str, line: usize, content: &str) -> SearchResult {
        SearchResult {
            path: PathBuf::from(path),
            line_number: line,
            content: content.to_string(),
        }
    }

    #[test]
    fn stale_search_generation_is_rejected() {
        assert!(request_is_current(7, 7));
        assert!(!request_is_current(8, 7));
    }

    #[test]
    fn non_empty_results_select_the_list_content_state() {
        assert_eq!(
            search_content_state("rgitui", true, false, false, 28),
            SearchContentState::Results
        );
    }

    #[test]
    fn a_search_in_flight_says_so_until_results_arrive() {
        assert_eq!(
            search_content_state("rgitui", false, true, false, 0),
            SearchContentState::Searching
        );
        assert_eq!(
            search_content_state("rgitui", true, false, false, 0),
            SearchContentState::NoResults
        );
        // Typed, but not searched for yet.
        assert_eq!(
            search_content_state("r", false, false, false, 0),
            SearchContentState::Prompt
        );
        assert_eq!(
            search_content_state("", true, false, false, 0),
            SearchContentState::Prompt
        );
        assert_eq!(
            search_content_state("rgitui", true, true, true, 0),
            SearchContentState::Error
        );
    }

    #[test]
    fn results_are_grouped_under_one_heading_per_file() {
        let results = vec![
            search_result("src/a.rs", 3, "a"),
            search_result("src/a.rs", 9, "b"),
            search_result("README.md", 1, "c"),
        ];
        let (rows, result_rows) = group_results(&results);
        assert_eq!(
            rows,
            vec![
                SearchRow::File {
                    name: "a.rs".into(),
                    directory: "src".into(),
                    matches: 2,
                },
                SearchRow::Match(0),
                SearchRow::Match(1),
                SearchRow::File {
                    name: "README.md".into(),
                    directory: "".into(),
                    matches: 1,
                },
                SearchRow::Match(2),
            ]
        );
        assert_eq!(result_rows, vec![1, 2, 4]);
    }

    fn marked(content: &str, query: &str, options: SearchOptions) -> Vec<String> {
        let matcher = occurrences(query, options);
        let (text, ranges) = match_excerpt(content, matcher.as_ref());
        ranges
            .into_iter()
            .map(|range| text[range].to_string())
            .collect()
    }

    #[test]
    fn the_matches_marked_are_the_ones_searched_for() {
        let plain = SearchOptions::default();
        assert_eq!(marked("Set a.b, SET axb", "a.b", plain), ["a.b"]);
        assert_eq!(marked("Set SET set", "set", plain), ["Set", "SET", "set"]);
        assert_eq!(marked("Set SET set", "Set", plain), ["Set"]);
        let case = SearchOptions {
            match_case: true,
            ..plain
        };
        assert_eq!(marked("Set SET set", "set", case), ["set"]);
        let word = SearchOptions {
            whole_word: true,
            ..plain
        };
        assert_eq!(marked("reset set set_all", "set", word), ["set"]);
        assert_eq!(marked("f(x) x", "(x)", word), Vec::<String>::new());
        assert_eq!(marked("f (x) x", "(x)", word), ["(x)"]);
        let regex = SearchOptions {
            regex: true,
            ..plain
        };
        assert_eq!(
            marked("foo1 bar foo22", "foo[0-9]+", regex),
            ["foo1", "foo22"]
        );
        // Not an expression: listed without marks rather than not at all.
        assert_eq!(marked("a(b", "a(", regex), Vec::<String>::new());
    }

    #[test]
    fn excerpt_drops_indentation_and_marks_every_occurrence() {
        let matcher = occurrences("diff", SearchOptions::default());
        let (text, ranges) = match_excerpt("    let diff = diff + 1;", matcher.as_ref());
        assert_eq!(text, "let diff = diff + 1;");
        assert_eq!(ranges, vec![4..8, 11..15]);
    }

    #[test]
    fn a_line_that_fits_is_never_cut() {
        let matcher = occurrences("needle", SearchOptions::default());
        let line = format!("{} needle", "x".repeat(200));
        assert_eq!(match_excerpt(&line, matcher.as_ref()).0, line);
    }

    #[test]
    fn excerpt_of_a_long_line_keeps_the_match_in_view() {
        let line = format!("{}needle{}", "x".repeat(1000), "y".repeat(1000));
        let matcher = occurrences("needle", SearchOptions::default());
        let (text, ranges) = match_excerpt(&line, matcher.as_ref());
        assert!(text.starts_with('…'));
        assert!(text.ends_with('…'));
        assert_eq!(ranges.len(), 1);
        assert!(ranges[0].start < 64, "match at {:?}", ranges[0]);
        assert_eq!(&text[ranges[0].clone()], "needle");
    }

    #[test]
    fn excerpt_never_splits_a_character() {
        let line = "é".repeat(500);
        let (text, ranges) = match_excerpt(&line, None);
        assert!(ranges.is_empty());
        assert!(text.ends_with('…'));
    }
}
