use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, uniform_list, App, ClickEvent, Context, ElementId, EventEmitter, FocusHandle,
    ListHorizontalSizingBehavior, ListSizingBehavior, Render, ScrollStrategy, SharedString,
    StyledText, UniformListScrollHandle, WeakEntity, Window,
};
use rgitui_diff::{CodeColors, LineHighlights};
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
    /// Show this commit, with the file as it was called then.
    CommitSelected {
        oid: git2::Oid,
        path: PathBuf,
    },
    Dismissed,
    SwitchToHistory,
    SwitchToDiff,
}

/// How one blame row is drawn, worked out once when the blame arrives rather
/// than per row per frame.
///
/// A block is a run of consecutive lines from one commit. Only its first row
/// carries the commit's details, and blocks alternate shading so the eye can
/// find where one ends.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BlameRowStyle {
    starts_block: bool,
    shaded: bool,
    /// How recent the line's commit is among those of the file, from 0 for
    /// the oldest to 1 for the newest.
    recency: f32,
}

/// The row styles for `lines`, one per line.
fn blame_row_styles(lines: &[BlameLine]) -> Vec<BlameRowStyle> {
    let mut times: Vec<_> = lines.iter().map(|line| line.entry.time).collect();
    times.sort_unstable();
    times.dedup();
    let newest = times.len().saturating_sub(1).max(1) as f32;

    let mut styles = Vec::with_capacity(lines.len());
    let mut shaded = true;
    for (ix, line) in lines.iter().enumerate() {
        let starts_block = ix == 0 || lines[ix - 1].entry.oid != line.entry.oid;
        if starts_block {
            shaded = !shaded;
        }
        let rank = times.binary_search(&line.entry.time).unwrap_or(0);
        styles.push(BlameRowStyle {
            starts_block,
            shaded,
            recency: rank as f32 / newest,
        });
    }
    styles
}

/// The most of a line that is drawn. The blame of a minified file is still
/// worth having; shaping tens of kilobytes for each of its rows is not.
const MAX_DRAWN_BYTES: usize = 2_000;

fn drawn_part(line: &str) -> &str {
    &line[..line.floor_char_boundary(MAX_DRAWN_BYTES)]
}

/// The row whose text is likely the widest, for the list's scroll range.
fn widest_row(lines: &[BlameLine]) -> Option<usize> {
    lines
        .iter()
        .enumerate()
        .max_by_key(|(_, line)| line.content.len().min(MAX_DRAWN_BYTES))
        .map(|(ix, _)| ix)
}

/// A blame viewer panel that shows per-line annotations for a file.
pub struct BlameView {
    lines: Arc<Vec<BlameLine>>,
    row_styles: Arc<Vec<BlameRowStyle>>,
    widest_row: Option<usize>,
    /// The code's colours, one entry per line once they are worked out.
    highlights: Arc<Vec<LineHighlights>>,
    /// The colours `highlights` is in, or is being worked out in.
    colors: Option<CodeColors>,
    highlighting: Option<gpui::Task<()>>,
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
            widest_row: None,
            highlights: Arc::default(),
            colors: None,
            highlighting: None,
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
        self.widest_row = widest_row(&lines);
        self.lines = Arc::new(lines);
        self.highlights = Arc::default();
        self.colors = None;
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
        self.widest_row = None;
        self.highlights = Arc::default();
        self.colors = None;
        self.highlighting = None;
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

    /// Show the commit that last changed line `row`, if one did.
    fn open_commit(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(line) = self.lines.get(row) {
            if !line.entry.is_uncommitted() {
                cx.emit(BlameViewEvent::CommitSelected {
                    oid: line.entry.oid,
                    path: PathBuf::from(&*line.entry.path),
                });
            }
        }
    }

    /// Colour the code in the colours in force, unless it is already in them.
    fn ensure_highlights(&mut self, cx: &mut Context<Self>) {
        let colors = CodeColors::active(cx.theme().appearance);
        if self.colors.as_ref() == Some(&colors) {
            return;
        }
        self.colors = Some(colors.clone());
        let lines = self.lines.clone();
        let path = self.file_path.clone().unwrap_or_default();
        // Replacing the task drops the one for the previous file.
        self.highlighting = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let highlights = cx
                .background_executor()
                .spawn(async move {
                    colors.highlight_lines(lines.iter().map(|line| line.content.as_str()), &path)
                })
                .await;
            this.update(cx, |this, cx| {
                this.highlights = Arc::new(highlights);
                cx.notify();
            })
            .ok();
        }));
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

        self.ensure_highlights(cx);

        let colors = cx.colors();
        let lines = self.lines.clone();
        let row_styles = self.row_styles.clone();
        let highlights = self.highlights.clone();
        let line_count = lines.len();
        let view: WeakEntity<BlameView> = cx.weak_entity();

        let editor_bg = colors.editor_background;
        let text_color = colors.text;
        let text_muted = colors.text_muted;
        let text_placeholder = colors.text_placeholder;
        let border_variant = colors.border_variant;
        let accent = colors.accent;
        let uncommitted = Color::Modified.color(cx);
        // Alternate blocks are told apart by a faint wash of the text colour
        // rather than by a second surface colour, which some themes make
        // almost identical to the editor background.
        let shaded_bg = editor_bg.blend(text_color.opacity(0.035));
        // Blended rather than laid over: the annotations stay put while the
        // code scrolls under them, so their background has to be opaque.
        let hover_bg = editor_bg.blend(colors.ghost_element_hover);
        let selected_bg = editor_bg.blend(colors.ghost_element_selected);
        let highlight_bg = editor_bg.blend(colors.ghost_element_active);

        let compactness = cx.global::<SettingsState>().settings().compactness;
        let code_scale = cx.typography().code_scale();
        let rem_size = window.rem_size();
        let row_height =
            crate::row_height::code_row_height(compactness.spacing(20.0), rem_size, code_scale);
        let scroll = self.scroll_handle.0.borrow().base_handle.clone();
        // A share of the pane as it was last laid out, or of the window before
        // that, and without the commit's subject where that leaves no room to
        // read one.
        let pane_width = match scroll.bounds().size.width {
            width if width > px(0.) => width,
            _ => window.viewport_size().width * 0.6,
        };
        let annotation_width =
            (pane_width * 0.42).clamp(scaled_px(210., rem_size), scaled_px(400., rem_size));
        let show_summary = annotation_width >= scaled_px(300., rem_size);
        let author_width = scaled_px(92., rem_size);
        let highlighted_row = self.highlighted_row;
        let selected_line = self.selected_line;
        // Wide enough for the file's largest line number, so the column does
        // not waste space on short files or clip long ones.
        let line_number_width = px(line_count.to_string().len() as f32 * 8.0 * code_scale + 16.0);
        let gutter_width = annotation_width + line_number_width;

        let list = uniform_list(
            "blame-lines",
            line_count,
            move |range: Range<usize>, window: &mut Window, cx: &mut App| {
                let mut code_style = window.text_style();
                code_style.color = text_color;
                let code_font = cx.typography().code_font();
                code_style.font_family = code_font.family.clone();
                code_style.font_features = code_font.features.clone();
                code_style.font_fallbacks = code_font.fallbacks.clone();
                // How far the code has been scrolled sideways: the gutter is
                // drawn that much further right, so it stays where it is.
                let scrolled = -scroll.offset().x;
                range
                    .map(|i| {
                        let line = &lines[i];
                        let entry = &line.entry;
                        let BlameRowStyle {
                            starts_block,
                            shaded,
                            recency,
                        } = row_styles[i];
                        let is_uncommitted = entry.is_uncommitted();

                        let effective_bg = if selected_line == Some(i) {
                            selected_bg
                        } else if highlighted_row == Some(i) {
                            highlight_bg
                        } else if shaded {
                            shaded_bg
                        } else {
                            editor_bg
                        };

                        // The newer the commit, the stronger the bar.
                        let age_bar =
                            div()
                                .w(px(3.))
                                .h_full()
                                .flex_shrink_0()
                                .bg(if is_uncommitted {
                                    uncommitted
                                } else {
                                    accent.opacity(0.12 + 0.88 * recency * recency)
                                });
                        let annotation = div()
                            .w(annotation_width)
                            .flex_shrink_0()
                            .h_full()
                            .h_flex()
                            .gap_2()
                            .pr_2()
                            .text_xs()
                            .child(age_bar)
                            .when(starts_block && is_uncommitted, |el| {
                                el.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(uncommitted)
                                        .child(t!("blame.uncommitted")),
                                )
                            })
                            .when(starts_block && !is_uncommitted, |el| {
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
                                        .child(SharedString::from(entry.short_id.clone())),
                                )
                                .when(show_summary, |el| {
                                    el.child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(text_color.opacity(0.85))
                                            .child(SharedString::from(entry.summary.clone())),
                                    )
                                })
                                .child(
                                    div()
                                        .map(|el| {
                                            if show_summary {
                                                el.w(author_width).flex_shrink_0()
                                            } else {
                                                el.flex_1().min_w_0()
                                            }
                                        })
                                        .truncate()
                                        .text_color(text_muted)
                                        .child(SharedString::from(entry.author.clone())),
                                )
                                .child(
                                    div()
                                        .w(rems_from_px(30.))
                                        .flex_shrink_0()
                                        .flex()
                                        .justify_end()
                                        .text_color(text_placeholder)
                                        .child(crate::time::format_relative_time_abbreviated(
                                            entry.time.timestamp(),
                                        )),
                                )
                            });
                        let gutter = div()
                            .id(ElementId::NamedInteger("blame-gutter".into(), i as u64))
                            .tooltip({
                                let sha = entry.short_id.clone();
                                let author = entry.author.clone();
                                let email = entry.email.clone();
                                let summary = entry.summary.clone();
                                let timestamp = entry.time.timestamp();
                                move |window, cx| {
                                    let text = if is_uncommitted {
                                        t!("blame.uncommitted.tooltip")
                                    } else {
                                        t!(
                                            "blame.tooltip",
                                            summary = summary.to_string(),
                                            sha = sha.clone(),
                                            author = author.clone(),
                                            email = email.clone(),
                                            when =
                                                crate::time::format_relative_time_full(timestamp)
                                        )
                                    };
                                    Tooltip::text(text)(window, cx)
                                }
                            })
                            .absolute()
                            .left(scrolled)
                            .top_0()
                            .bottom_0()
                            .w(gutter_width)
                            .h_flex()
                            .bg(effective_bg)
                            .group_hover("blame-row", move |s| s.bg(hover_bg))
                            .border_r_1()
                            .border_color(border_variant)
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
                            );

                        let content = drawn_part(&line.content);
                        let colours = highlights
                            .get(i)
                            .into_iter()
                            .flat_map(|line| line.iter())
                            .filter(|(range, _)| range.end <= content.len())
                            .cloned();
                        let code = StyledText::new(content.to_string())
                            .with_default_highlights(&code_style, colours);

                        let view_row = view.clone();
                        div()
                            .id(ElementId::NamedInteger("blame-line".into(), i as u64))
                            .group("blame-row")
                            .relative()
                            .h_flex()
                            .h(row_height)
                            .w_full()
                            .bg(effective_bg)
                            .hover(move |s| s.bg(hover_bg))
                            .pl(gutter_width + px(8.))
                            .pr(px(14.))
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
                            .child(
                                div()
                                    .flex_1()
                                    .whitespace_nowrap()
                                    .code_text(cx)
                                    .text_color(text_color)
                                    .child(code),
                            )
                            .child(gutter)
                            .into_any_element()
                    })
                    .collect()
            },
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item(self.widest_row)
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
            .child(
                Scrollbar::horizontal("blame-horizontal-scrollbar", self.scroll_handle.clone())
                    .overlay(),
            )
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
    /// Records the blame lines, the row styles derived from them and the
    /// colours of the code.
    pub(crate) fn census(&self, census: &mut rgitui_perf::Census) -> usize {
        census.enter("lines", &self.lines)
            + census.enter("row_styles", &self.row_styles)
            + census.enter("highlights", &Highlights(&self.highlights))
    }
}

/// Three plain numbers and flags, held in the vector's own buffer.
#[cfg(feature = "perf")]
impl rgitui_perf::HeapSize for BlameRowStyle {
    fn heap_size(&self, _census: &mut rgitui_perf::Census) -> usize {
        0
    }
}

/// The coloured runs of every line, one allocation a line.
#[cfg(feature = "perf")]
struct Highlights<'a>(&'a Vec<LineHighlights>);

#[cfg(feature = "perf")]
impl rgitui_perf::HeapSize for Highlights<'_> {
    fn heap_size(&self, _census: &mut rgitui_perf::Census) -> usize {
        self.0.capacity() * std::mem::size_of::<LineHighlights>()
            + self
                .0
                .iter()
                .map(|runs| std::mem::size_of_val(&**runs))
                .sum::<usize>()
    }

    fn heap_count(&self) -> Option<usize> {
        Some(self.0.len())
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
                summary: "Change it".into(),
                path: "src/main.rs".into(),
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
        let starts: Vec<bool> = blame_row_styles(&lines)
            .iter()
            .map(|style| style.starts_block)
            .collect();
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
            if pair[1].starts_block {
                assert_ne!(pair[0].shaded, pair[1].shaded);
            } else {
                assert_eq!(pair[0].shaded, pair[1].shaded);
            }
        }
    }

    #[test]
    fn the_first_block_is_unshaded() {
        let lines = vec![make_blame_line(A, 1, "one")];
        let first = blame_row_styles(&lines)[0];
        assert!(first.starts_block && !first.shaded);
    }

    #[test]
    fn recency_runs_from_the_oldest_commit_to_the_newest() {
        let mut lines = vec![
            make_blame_line(A, 1, "one"),
            make_blame_line(B, 2, "two"),
            make_blame_line(C, 3, "three"),
        ];
        lines[0].entry.time = Utc.with_ymd_and_hms(2024, 3, 1, 0, 0, 0).unwrap();
        lines[1].entry.time = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();
        lines[2].entry.time = Utc.with_ymd_and_hms(2024, 2, 1, 0, 0, 0).unwrap();
        let recency: Vec<f32> = blame_row_styles(&lines)
            .iter()
            .map(|style| style.recency)
            .collect();
        assert_eq!(recency, [1.0, 0.0, 0.5]);
    }

    #[test]
    fn a_very_long_line_is_drawn_in_part() {
        assert_eq!(drawn_part("short"), "short");
        let long = "é".repeat(MAX_DRAWN_BYTES);
        assert!(drawn_part(&long).len() <= MAX_DRAWN_BYTES);
    }
}
