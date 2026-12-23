use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, uniform_list, App, ClickEvent, Context, ElementId, EventEmitter, FocusHandle,
    ListSizingBehavior, Render, ScrollStrategy, SharedString, UniformListScrollHandle, WeakEntity,
    Window,
};
use rgitui_git::BlameLine;
use rgitui_i18n::{t, tp};
use rgitui_settings::SettingsState;
use rgitui_theme::{rems_from_px, scaled_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{EmptyState, Label, LabelSize, Scrollbar, Tooltip};

use crate::keymap;
use crate::CommandId;

/// Events emitted by the blame view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlameViewEvent {
    CommitSelected(String),
    Dismissed,
    SwitchToHistory,
    SwitchToDiff,
}

/// How one blame row is drawn, worked out once when the blame arrives rather
/// than per row per frame: `(starts_block, shaded)`.
///
/// A block is a run of consecutive lines from one commit. Only its first row
/// carries the author, age and hash, and blocks alternate shading so the eye
/// can find where one ends.
type BlameRowStyle = (bool, bool);

/// The row styles for `lines`, one per line.
fn blame_row_styles(lines: &[BlameLine]) -> Vec<BlameRowStyle> {
    let mut styles = Vec::with_capacity(lines.len());
    let mut shaded = true;
    for (ix, line) in lines.iter().enumerate() {
        let starts_block = ix == 0 || lines[ix - 1].entry.oid != line.entry.oid;
        if starts_block {
            shaded = !shaded;
        }
        styles.push((starts_block, shaded));
    }
    styles
}

/// A blame viewer panel that shows per-line annotations for a file.
pub struct BlameView {
    lines: Arc<Vec<BlameLine>>,
    row_styles: Arc<Vec<BlameRowStyle>>,
    file_path: Option<String>,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    selected_line: Option<usize>,
    highlighted_row: Option<usize>,
}

impl EventEmitter<BlameViewEvent> for BlameView {}

impl BlameView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            lines: Arc::new(Vec::new()),
            row_styles: Arc::new(Vec::new()),
            file_path: None,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            selected_line: None,
            highlighted_row: None,
        }
    }

    /// Show `lines` for `file_path`. New blame for the file already shown — the
    /// file was edited while its blame was open — keeps the reader's place;
    /// another file starts at the top.
    pub fn set_blame(&mut self, lines: Vec<BlameLine>, file_path: String, cx: &mut Context<Self>) {
        let same_file = self.file_path.as_deref() == Some(file_path.as_str());
        self.row_styles = Arc::new(blame_row_styles(&lines));
        self.lines = Arc::new(lines);
        self.file_path = Some(file_path);
        if same_file {
            let last = self.lines.len().checked_sub(1);
            self.highlighted_row = self
                .highlighted_row
                .zip(last)
                .map(|(row, last)| row.min(last));
            self.selected_line = self
                .selected_line
                .zip(last)
                .map(|(row, last)| row.min(last));
        } else {
            self.highlighted_row = None;
            self.selected_line = None;
            self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.lines = Arc::new(Vec::new());
        self.row_styles = Arc::new(Vec::new());
        self.file_path = None;
        self.highlighted_row = None;
        self.selected_line = None;
        cx.notify();
    }

    pub fn has_data(&self) -> bool {
        !self.lines.is_empty()
    }

    pub fn file_path(&self) -> Option<&str> {
        self.file_path.as_deref()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    /// Runs a keyboard command scoped to `BlameView` or to the shared `List`
    /// group. Esc is a *navigation* here — back to the diff — which is why the
    /// view owns `BlameShowDiff` instead of leaning on `menu::Cancel`.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        let line_count = self.lines.len();

        match cmd {
            CommandId::BlameShowDiff => cx.emit(BlameViewEvent::SwitchToDiff),
            CommandId::BlameShowHistory => cx.emit(BlameViewEvent::SwitchToHistory),
            CommandId::Cancel => cx.emit(BlameViewEvent::Dismissed),
            _ if line_count == 0 => {}
            CommandId::SelectNext => self.highlight_row(
                self.highlighted_row
                    .map_or(0, |row| (row + 1).min(line_count - 1)),
                ScrollStrategy::Nearest,
                cx,
            ),
            CommandId::SelectPrev => self.highlight_row(
                self.highlighted_row.map_or(0, |row| row.saturating_sub(1)),
                ScrollStrategy::Nearest,
                cx,
            ),
            CommandId::SelectFirst => self.highlight_row(0, ScrollStrategy::Top, cx),
            CommandId::SelectLast => self.highlight_row(line_count - 1, ScrollStrategy::Bottom, cx),
            CommandId::Confirm => {
                if let Some(row) = self.highlighted_row {
                    self.open_commit(row, cx);
                }
            }
            // A command this view does not own falls through to the next handler
            // out, and finally to the focused text field.
            _ => cx.propagate(),
        }
    }

    /// Moves the keyboard highlight and scrolls it into view.
    fn highlight_row(&mut self, row: usize, strategy: ScrollStrategy, cx: &mut Context<Self>) {
        self.highlighted_row = Some(row);
        self.scroll_handle.scroll_to_item(row, strategy);
        cx.notify();
    }

    /// Show the commit that last changed line `row` in the graph.
    fn open_commit(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(line) = self.lines.get(row) {
            cx.emit(BlameViewEvent::CommitSelected(line.entry.oid.to_string()));
        }
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let editor_bg = cx.colors().editor_background;
        let (title, hint) = if self.file_path.is_some() {
            (t!("blame.no_lines"), None)
        } else {
            (t!("blame.empty"), Some(t!("blame.empty_hint")))
        };

        div()
            .id("blame-view")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "BlameView List",
                    &["Menu", "BlameView"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(editor_bg)
            .child(match hint {
                Some(hint) => EmptyState::new(title).description(hint),
                None => EmptyState::new(title),
            })
            .into_any_element()
    }
}

/// The header naming the file a history or blame view is about: the file name
/// first, its directory after it in a quieter colour, and a count at the end.
pub(crate) fn file_view_header(path: Option<&str>, count: SharedString, cx: &App) -> gpui::Div {
    let colors = cx.colors();
    let path = path.unwrap_or_default();
    let (name, directory) = match path.rfind(['/', '\\']) {
        Some(split) => (&path[split + 1..], &path[..split]),
        None => (path, ""),
    };
    div()
        .h_flex()
        .w_full()
        .h(rems_from_px(26.))
        .flex_shrink_0()
        .px_2()
        .gap_1p5()
        .bg(colors.toolbar_background)
        .border_b_1()
        .border_color(colors.border_variant)
        .child(
            div()
                .flex_shrink_0()
                .child(Label::new(SharedString::from(name.to_string())).size(LabelSize::Small)),
        )
        .child(
            div().flex_1().min_w_0().child(
                Label::new(SharedString::from(directory.to_string()))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .truncate(),
            ),
        )
        .child(
            div().flex_shrink_0().child(
                Label::new(count)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            ),
        )
}

impl Render for BlameView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.lines.is_empty() {
            return self.render_empty_state(cx);
        }

        let colors = cx.colors();
        let lines = self.lines.clone();
        let row_styles = self.row_styles.clone();
        let line_count = lines.len();
        let view: WeakEntity<BlameView> = cx.weak_entity();

        let editor_bg = colors.editor_background;
        let text_color = colors.text;
        let text_muted = colors.text_muted;
        let text_placeholder = colors.text_placeholder;
        let border_variant = colors.border_variant;
        // Alternate blocks are told apart by a faint wash of the text colour
        // rather than by a second surface colour, which some themes make
        // almost identical to the editor background.
        let shaded_bg = editor_bg.blend(gpui::Hsla {
            a: 0.05,
            ..text_color
        });
        let ghost_hover = colors.ghost_element_hover;
        let selected_bg = colors.ghost_element_selected;
        let highlight_bg = colors.ghost_element_active;

        let compactness = cx.global::<SettingsState>().settings().compactness;
        let code_scale = cx.typography().code_scale();
        let row_height = crate::row_height::code_row_height(
            compactness.spacing(20.0),
            window.rem_size(),
            code_scale,
        );
        let annotation_width = scaled_px(240., window.rem_size());
        let highlighted_row = self.highlighted_row;
        let selected_line = self.selected_line;
        // Wide enough for the file's largest line number, so the column does
        // not waste space on short files or clip long ones.
        let line_number_width = px(line_count.to_string().len() as f32 * 8.0 * code_scale + 16.0);

        let list = uniform_list(
            "blame-lines",
            line_count,
            move |range: Range<usize>, _window: &mut Window, cx: &mut App| {
                range
                    .map(|i| {
                        let line = &lines[i];
                        let (starts_block, shaded) = row_styles[i];

                        let effective_bg = if selected_line == Some(i) {
                            selected_bg
                        } else if highlighted_row == Some(i) {
                            highlight_bg
                        } else if shaded {
                            shaded_bg
                        } else {
                            editor_bg
                        };

                        let annotation = div()
                            .w(annotation_width)
                            .flex_shrink_0()
                            .h_full()
                            .h_flex()
                            .gap_2()
                            .pl_2()
                            .pr_1()
                            .border_r_1()
                            .border_color(border_variant)
                            .text_xs()
                            .when(starts_block, |el| {
                                let view_commit = view.clone();
                                el.child(
                                    div()
                                        .id(ElementId::NamedInteger("blame-sha".into(), i as u64))
                                        .flex_shrink_0()
                                        .code_font_family(cx)
                                        .text_color(text_muted)
                                        .cursor_pointer()
                                        .hover(|s| s.text_color(text_color).underline())
                                        .tooltip(Tooltip::text(t!("blame.show_commit")))
                                        .on_click(
                                            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                                view_commit
                                                    .update(cx, |this, cx| this.open_commit(i, cx))
                                                    .ok();
                                            },
                                        )
                                        .child(SharedString::from(line.entry.short_id.clone())),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_color(text_muted)
                                        .child(SharedString::from(line.entry.author.clone())),
                                )
                                .child(
                                    div().flex_shrink_0().text_color(text_placeholder).child(
                                        crate::time::format_relative_time_abbreviated(
                                            line.entry.time.timestamp(),
                                        ),
                                    ),
                                )
                            });

                        let view_row = view.clone();
                        div()
                            .id(ElementId::NamedInteger("blame-line".into(), i as u64))
                            .h_flex()
                            .h(row_height)
                            .w_full()
                            .bg(effective_bg)
                            .when(starts_block && i > 0, |el| {
                                el.border_t_1().border_color(border_variant)
                            })
                            .hover(move |s| s.bg(ghost_hover))
                            .tooltip({
                                let sha = line.entry.short_id.clone();
                                let author = line.entry.author.clone();
                                let email = line.entry.email.clone();
                                let timestamp = line.entry.time.timestamp();
                                move |window, cx| {
                                    Tooltip::text(t!(
                                        "blame.tooltip",
                                        sha = sha.clone(),
                                        author = author.clone(),
                                        email = email.clone(),
                                        when = crate::time::format_relative_time_full(timestamp)
                                    ))(window, cx)
                                }
                            })
                            .on_click(move |event: &ClickEvent, _: &mut Window, cx: &mut App| {
                                view_row
                                    .update(cx, |this, cx| {
                                        this.highlighted_row = Some(i);
                                        this.selected_line = Some(i);
                                        if event.click_count() >= 2 {
                                            this.open_commit(i, cx);
                                        }
                                        cx.notify();
                                    })
                                    .ok();
                            })
                            .child(annotation)
                            .child(
                                div()
                                    .w(line_number_width)
                                    .flex_shrink_0()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .pr_2()
                                    .code_text(cx)
                                    .text_color(text_placeholder)
                                    .child(SharedString::from(line.line_no.to_string())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .overflow_hidden()
                                    .code_text(cx)
                                    .text_color(text_color)
                                    .whitespace_nowrap()
                                    .child(SharedString::from(line.content.clone())),
                            )
                            .into_any_element()
                    })
                    .collect()
            },
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .flex_grow(1.0)
        .track_scroll(&self.scroll_handle);

        div()
            .id("blame-view")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "BlameView List",
                    &["Menu", "BlameView"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(editor_bg)
            .child(file_view_header(
                self.file_path.as_deref(),
                tp!("blame.lines", line_count),
                cx,
            ))
            .child(list)
            .child(Scrollbar::vertical("blame-scrollbar", self.scroll_handle.clone()).overlay())
            .into_any_element()
    }
}

/// The blame view's share of the heap census.
///
/// Blame is the view most likely to be the largest thing in the app after the
/// commit graph: it holds the entire file, one [`rgitui_git::BlameLine`] per
/// line, and every line carries its own copy of the author name, email and
/// short id even where a thousand consecutive lines came from one commit. That
/// duplication is real and is charged here rather than smoothed away.
#[cfg(feature = "perf")]
impl BlameView {
    /// Records the blame lines and the row styles derived from them.
    pub(crate) fn census(&self, census: &mut rgitui_perf::Census) -> usize {
        census.enter("lines", &self.lines) + census.enter("row_styles", &self.row_styles)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use git2::Oid;
    use rgitui_git::BlameEntry;

    fn make_blame_line(oid: &str, line_no: usize, content: &str) -> BlameLine {
        BlameLine {
            line_no,
            content: content.to_string(),
            entry: BlameEntry {
                oid: Oid::from_str(oid).unwrap(),
                short_id: oid[..7].to_string(),
                author: "Test Author".to_string(),
                email: "test@example.com".to_string(),
                time: Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap(),
                start_line: line_no,
                line_count: 1,
            },
        }
    }

    const A: &str = "aaaa000000000000000000000000000000000000";
    const B: &str = "bbbb000000000000000000000000000000000000";
    const C: &str = "cccc000000000000000000000000000000000000";

    #[test]
    fn no_lines_have_no_styles() {
        assert!(blame_row_styles(&[]).is_empty());
    }

    #[test]
    fn only_the_first_line_of_a_block_starts_it() {
        let lines = vec![
            make_blame_line(A, 1, "one"),
            make_blame_line(A, 2, "two"),
            make_blame_line(B, 3, "three"),
        ];
        let starts: Vec<bool> = blame_row_styles(&lines).iter().map(|s| s.0).collect();
        assert_eq!(starts, vec![true, false, true]);
    }

    /// Shading alternates per block, not per commit: commit A and commit C are
    /// first seen an even distance apart, but adjacent blocks must still
    /// differ, and a commit that returns later is shaded for where it is.
    #[test]
    fn adjacent_blocks_are_always_shaded_differently() {
        let lines = vec![
            make_blame_line(A, 1, "one"),
            make_blame_line(B, 2, "two"),
            make_blame_line(C, 3, "three"),
            make_blame_line(A, 4, "four"),
            make_blame_line(A, 5, "five"),
        ];
        let styles = blame_row_styles(&lines);
        for pair in styles.windows(2) {
            let (_, first_shaded) = pair[0];
            let (starts_block, second_shaded) = pair[1];
            if starts_block {
                assert_ne!(first_shaded, second_shaded);
            } else {
                assert_eq!(first_shaded, second_shaded);
            }
        }
    }

    #[test]
    fn the_first_block_is_unshaded() {
        let lines = vec![make_blame_line(A, 1, "one")];
        assert_eq!(blame_row_styles(&lines), vec![(true, false)]);
    }
}
