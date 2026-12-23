//! How a row of the diff is drawn: the unified, side-by-side and conflict
//! layouts, built once per frame for the rows on screen.
//!
//! Every row is in two zones. The gutter — the line numbers and the `+`/`-`
//! cell — selects whole rows, which is what staging by line acts on. The code
//! is selectable text: a drag there selects characters, a double click a
//! word, a triple click the line. Starting a selection in either zone ends
//! the one in the other.
//!
//! A row stretches every column to its own height, so when one side of a
//! side-by-side pair wraps onto more lines than the other, the shorter side,
//! its gutter and the divider still fill the row.

use std::collections::HashSet;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, App, ClickEvent, Context, CursorStyle, Div, ElementId, Font, FontWeight,
    HighlightStyle, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, ScrollHandle,
    SharedString, StyledText, TextRun, TextStyle, WeakEntity, Window,
};
use rgitui_git::{DiffSelection, LineEnding};
use rgitui_i18n::t;
use rgitui_theme::{scaled_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Label, LabelSize, SelectableText, SelectionColors, Separator, TextKey, TextSelection,
};

use crate::styled::{LineKey, StyledLine};
use crate::views::RowSet;
use crate::{
    file_view, hunk_action_group, line_number_label, row_background, ConflictChoice, DiffOperation,
    DiffViewer, DisplayLineKind, DisplayRow, HunkActionColors, SideBySideLineKind, SideBySideRow,
    ThreeWayLineKind, ThreeWayRow,
};

/// Text scopes of the rows: the unified diff and the whole file have one
/// column of text, the side-by-side view two and the conflict view three.
pub(crate) const UNIFIED_SCOPE: u64 = 0;
pub(crate) const OLD_SCOPE: u64 = 1;
pub(crate) const NEW_SCOPE: u64 = 2;
pub(crate) const RESULT_SCOPE: u64 = 2;
pub(crate) const INCOMING_SCOPE: u64 = 3;

/// The width of the gutter of a side-by-side or conflict column when line
/// numbers are hidden: enough to press on to select the row. At the default
/// code font size, like every width and height here; they grow with it.
const BARE_GUTTER_WIDTH: f32 = 12.;
/// The width of the `+`/`-` cell of the unified gutter.
const SIGN_WIDTH: f32 = 18.;
/// The width of a conflict column's number cell.
const CONFLICT_NUMBER_WIDTH: f32 = 36.;
/// The height of a row at the default code font size and density.
pub(crate) const ROW_HEIGHT: f32 = 20.;

/// The height of a row of code: [`ROW_HEIGHT`] grown with the density setting
/// and the code font (`code_scale`, its size over the default), or with the
/// interface font where that has grown more, since a hunk's header holds
/// buttons and every row is as tall as the next.
pub(crate) fn row_height(
    code_scale: f32,
    rem_size: Pixels,
    compactness: rgitui_settings::Compactness,
) -> f32 {
    let base = compactness.spacing(ROW_HEIGHT);
    (base * code_scale).max(f32::from(scaled_px(base, rem_size)))
}

/// The style code text is shaped with: `base` — the window's text style,
/// which carries the interface font — in the code font at the code size,
/// coloured `color`, with rows `line_height` apart.
pub(crate) fn code_text_style(
    mut base: TextStyle,
    font: &Font,
    size: Pixels,
    color: Hsla,
    line_height: Pixels,
) -> TextStyle {
    base.font_family = font.family.clone();
    base.font_features = font.features.clone();
    base.font_fallbacks = font.fallbacks.clone();
    base.font_weight = font.weight;
    base.font_style = font.style;
    base.font_size = size.into();
    base.color = color;
    base.line_height = line_height.into();
    base
}

/// The runs a text of `len` bytes is shaped in: `style`, with `highlights`
/// (in order, not overlapping) laid over it.
pub(crate) fn text_runs(
    len: usize,
    style: &TextStyle,
    highlights: impl IntoIterator<Item = (std::ops::Range<usize>, HighlightStyle)>,
) -> Vec<TextRun> {
    let mut runs = Vec::new();
    let mut ix = 0;
    for (range, highlight) in highlights {
        if ix < range.start {
            runs.push(style.to_run(range.start - ix));
        }
        runs.push(style.clone().highlight(highlight).to_run(range.len()));
        ix = range.end;
    }
    if ix < len {
        runs.push(style.to_run(len - ix));
    }
    runs
}

/// The colours rows are drawn in, read from the theme once per frame.
#[derive(Clone, Copy)]
pub(crate) struct RowColors {
    pub editor_bg: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub placeholder: Hsla,
    pub border_variant: Hsla,
    pub vc_added: Hsla,
    pub vc_deleted: Hsla,
    pub added_line_bg: Hsla,
    pub deleted_line_bg: Hsla,
    pub added_gutter_bg: Hsla,
    pub deleted_gutter_bg: Hsla,
    pub empty_fill_bg: Hsla,
    pub conflict_line_bg: Hsla,
    pub conflict_gutter_bg: Hsla,
    pub resolved_line_bg: Hsla,
    pub gutter_bg: Hsla,
    pub line_number: Hsla,
    pub highlight_bg: Hsla,
    pub row_hover_bg: Hsla,
    pub selection_bg: Hsla,
    /// The bar at the left of a selected row.
    pub selection_bar: Hsla,
    pub hunk_header_bg: Hsla,
}

/// Horizontal scrolling shared by both sides of the side-by-side view when
/// lines are not wrapped.
#[derive(Clone)]
pub(crate) struct SharedScroll {
    pub handle: ScrollHandle,
    /// The width every column's text is laid out at, so every column scrolls
    /// as far as the widest line and none clamps the shared offset short.
    pub content_width: Pixels,
}

impl DiffViewer {
    /// What the rows of the diff on screen are drawn with this frame.
    pub(crate) fn row_painter(&self, window: &Window, cx: &mut Context<Self>) -> RowPainter {
        let colors = cx.colors();
        let editor_bg = colors.editor_background;
        let text = colors.text;
        let conflict = Color::Conflict.color(cx);
        // Row colours are flattened onto the editor background so the cursor,
        // selection and hover tints can be laid over them: `Hsla::blend` keeps
        // the alpha of the colour underneath, so a translucent base would make
        // every tint on top of it translucent too.
        let tint = |color: Hsla, alpha: f32| editor_bg.blend(Hsla { a: alpha, ..color });
        let row_colors = RowColors {
            editor_bg,
            text,
            text_muted: colors.text_muted,
            placeholder: colors.text_placeholder,
            border_variant: colors.border_variant,
            vc_added: colors.vc_added,
            vc_deleted: colors.vc_deleted,
            added_line_bg: tint(colors.vc_added, 0.12),
            deleted_line_bg: tint(colors.vc_deleted, 0.12),
            added_gutter_bg: tint(colors.vc_added, 0.20),
            deleted_gutter_bg: tint(colors.vc_deleted, 0.20),
            empty_fill_bg: tint(text, 0.04),
            conflict_line_bg: tint(conflict, 0.10),
            conflict_gutter_bg: tint(conflict, 0.18),
            resolved_line_bg: tint(colors.vc_added, 0.12),
            gutter_bg: tint(text, 0.04),
            // Line numbers sit a step below the code so the eye reads the
            // code first; the cursor's row lifts its numbers to full strength.
            line_number: colors.text_placeholder,
            highlight_bg: Hsla {
                a: 0.10,
                ..colors.text_accent
            },
            row_hover_bg: Hsla { a: 0.04, ..text },
            selection_bg: Hsla {
                a: 0.15,
                ..colors.text_accent
            },
            selection_bar: colors.accent,
            hunk_header_bg: tint(text, 0.05),
        };
        let selection_colors = SelectionColors {
            focused: colors.text_accent.opacity(0.3),
            unfocused: colors.text_muted.opacity(0.2),
        };
        let hunk_action_colors = HunkActionColors {
            border: colors.border_variant,
            background: editor_bg,
            // Stronger than the theme's `error_background`, which is made to
            // sit under error text and barely shows behind a small button.
            destructive_hover: Hsla {
                a: 0.28,
                ..cx.status().error
            },
        };
        let settings = cx.global::<rgitui_settings::SettingsState>().settings();
        let typography = cx.typography();
        let code_scale = typography.code_scale();
        let code_font_size = typography.code_font_size();
        let row_height = row_height(code_scale, window.rem_size(), settings.compactness);
        let show_numbers = settings.diff.show_line_numbers;
        let wrap = self.wrap_active(cx);
        // Wide enough for the largest line number either side shows; a fixed
        // width clipped the numbers of a hunk past line 9,999.
        let number_width = file_view::number_column_width(
            code_scale,
            self.diff
                .as_ref()
                .and_then(|diff| {
                    diff.hunks
                        .iter()
                        .map(|hunk| {
                            (hunk.old_start + hunk.old_lines).max(hunk.new_start + hunk.new_lines)
                        })
                        .max()
                })
                .unwrap_or(0) as usize,
        );
        let code_font = cx.typography().code_font().clone();
        let shared_scroll = (self.row_set() == RowSet::Split && !wrap).then(|| SharedScroll {
            handle: self.split_scroll.clone(),
            content_width: self.split_content_width(&code_font, code_font_size, window),
        });
        RowPainter {
            code_font,
            code_font_size,
            code_scale,
            view: cx.weak_entity(),
            selection: self.text_selection.clone(),
            selection_colors,
            palette: Arc::clone(&self.palette),
            three_way_palette: Arc::clone(&self.three_way_palette),
            expanded_lines: Arc::clone(&self.expanded_lines),
            highlighted_row: self.highlighted_row,
            selected_lines: self.selected_lines.clone(),
            selecting_text: self.selecting_text(),
            hunk_operations: self.operations(),
            picked_lines: self
                .picked_lines()
                .map(|picked| (picked.hunks, DiffSelection::Lines(picked.lines))),
            hunk_operations_blocked: self.content_options.ignores_whitespace(),
            hunk_action_colors,
            colors: row_colors,
            row_height,
            number_width,
            wrap,
            show_numbers,
            shared_scroll,
        }
    }

    /// How wide the longest line of either side of the side-by-side rows is
    /// drawn, with room for the padding and a cut-short line's note.
    fn split_content_width(&self, code_font: &Font, font_size: Pixels, window: &Window) -> Pixels {
        /// The space a cut-short line leaves for the note over its end.
        const NOTE_WIDTH: f32 = 280.;
        let mut longest: Option<&SharedString> = None;
        let mut clipped = false;
        for row in self.sbs_rows.iter() {
            let texts: [Option<&SharedString>; 2] = match row {
                SideBySideRow::Pair {
                    left_styled,
                    right_styled,
                    ..
                } => {
                    clipped |= left_styled.clip.is_some() || right_styled.clip.is_some();
                    [Some(left_styled.drawn()), Some(right_styled.drawn())]
                }
                SideBySideRow::Continuation { left, right, .. } => [Some(left), Some(right)],
                SideBySideRow::HunkHeader { .. } | SideBySideRow::NoNewline { .. } => [None, None],
            };
            for text in texts.into_iter().flatten() {
                if longest.is_none_or(|longest| text.len() > longest.len()) {
                    longest = Some(text);
                }
            }
        }
        let Some(longest) = longest.filter(|text| !text.is_empty()) else {
            return px(0.);
        };
        let run = TextRun {
            len: longest.len(),
            font: code_font.clone(),
            color: Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let width = window
            .text_system()
            .shape_line(longest.clone(), font_size, &[run], None)
            .width;
        width + px(18.) + px(if clipped { NOTE_WIDTH } else { 0. })
    }

    /// The rows of the diff in a virtualised list: `gpui::list`, which
    /// measures each row, when lines wrap, or a uniform list otherwise.
    /// `widest` seeds the uniform list's width so it scrolls sideways to the
    /// end of the longest line; without it the rows are the pane's width.
    pub(crate) fn rows_list(
        &self,
        id: &'static str,
        row_count: usize,
        wrap: bool,
        widest: Option<usize>,
        build: impl Fn(std::ops::Range<usize>, &mut Window, &mut App) -> Vec<AnyElement> + 'static,
    ) -> AnyElement {
        if wrap {
            // `gpui::list` caches per-row heights in a SumTree so only the
            // visible rows (plus overdraw) render each frame.
            let body = gpui::list(self.wrap_list_state.clone(), move |ix, window, cx| {
                build(ix..ix + 1, window, cx)
                    .into_iter()
                    .next()
                    .expect("a row builder returns exactly one row")
            })
            .with_sizing_behavior(gpui::ListSizingBehavior::Auto)
            .flex_grow(1.0);
            // A column parent gives the list a definite height to fill;
            // without it the list is 0px tall. `overflow_x_hidden` keeps a
            // line that cannot wrap from bleeding into neighbouring panels.
            div()
                .id(SharedString::from(format!("{id}-wrap")))
                .v_flex()
                .flex_grow(1.0)
                .min_h(px(0.))
                .min_w_0()
                .overflow_x_hidden()
                .child(body)
                .into_any_element()
        } else {
            let list = gpui::uniform_list(id, row_count, build)
                .with_sizing_behavior(gpui::ListSizingBehavior::Auto)
                .flex_grow(1.0)
                .track_scroll(&self.scroll_handle);
            match widest {
                Some(widest) => list
                    .with_horizontal_sizing_behavior(
                        gpui::ListHorizontalSizingBehavior::Unconstrained,
                    )
                    .with_width_from_item(Some(widest))
                    .into_any_element(),
                None => list.into_any_element(),
            }
        }
    }
}

/// One side of a side-by-side row, as [`RowPainter::split_column`] draws it.
struct SplitSide<'a> {
    /// Names the side's scroll area.
    id: &'static str,
    scope: u64,
    number: Option<usize>,
    line: &'a StyledLine,
    kind: SideBySideLineKind,
    note: Option<AnyElement>,
}

/// Everything a row needs to be drawn, captured once per frame.
#[derive(Clone)]
pub(crate) struct RowPainter {
    pub view: WeakEntity<DiffViewer>,
    /// The code font with its fallbacks and ligature setting.
    pub code_font: Font,
    pub code_font_size: Pixels,
    /// The code font size over the default, which row heights and gutter
    /// widths grow by.
    pub code_scale: f32,
    pub selection: TextSelection,
    pub selection_colors: SelectionColors,
    pub palette: Arc<[HighlightStyle]>,
    pub three_way_palette: Arc<[HighlightStyle]>,
    pub expanded_lines: Arc<HashSet<LineKey>>,
    pub highlighted_row: Option<usize>,
    pub selected_lines: Option<std::ops::Range<usize>>,
    /// Text is selected or being dragged over. The selection is then the only
    /// tint: the cursor's row and the row under the pointer are not tinted
    /// as well, which laid two or three shades over the rows a drag crossed.
    pub selecting_text: bool,
    pub hunk_operations: &'static [DiffOperation],
    /// The lines picked in line mode with the hunks they are in, whose buttons
    /// act on them.
    pub picked_lines: Option<(Vec<usize>, DiffSelection)>,
    /// Whitespace is ignored, so the hunks on screen are not the ones a patch
    /// would be built from: their buttons are shown disabled.
    pub hunk_operations_blocked: bool,
    pub hunk_action_colors: HunkActionColors,
    pub colors: RowColors,
    pub row_height: f32,
    pub number_width: f32,
    pub wrap: bool,
    pub show_numbers: bool,
    pub shared_scroll: Option<SharedScroll>,
}

impl RowPainter {
    fn is_cursor(&self, row: usize) -> bool {
        self.highlighted_row == Some(row)
    }

    fn is_selected(&self, row: usize) -> bool {
        self.selected_lines
            .as_ref()
            .is_some_and(|rows| rows.contains(&row))
    }

    /// `base` with the selection or cursor tint of row `row` laid over it.
    pub(crate) fn background(&self, base: Hsla, row: usize) -> Hsla {
        row_background(
            base,
            self.is_selected(row),
            self.is_cursor(row) && !self.selecting_text,
            self.colors.selection_bg,
            self.colors.highlight_bg,
        )
    }

    /// The bar that marks row `row` as selected at its left edge: over the
    /// colours of added and deleted lines a tint alone is easy to miss.
    fn selection_bar(&self, row: usize) -> Option<Div> {
        self.is_selected(row).then(|| {
            div()
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(px(2.))
                .bg(self.colors.selection_bar)
        })
    }

    /// `note` on a cut-short line, kept at the right edge of the pane however
    /// far the line runs past it, on a chip of its own so it does not read as
    /// more of the code it lies over.
    pub(crate) fn pinned_note(&self, note: AnyElement) -> Div {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            // Clear of the scrollbar over the rows' edge.
            .right(px(14.))
            .flex()
            .items_center()
            .child(
                div()
                    .px(px(6.))
                    .rounded_small()
                    .border_1()
                    .border_color(self.colors.border_variant)
                    .bg(self.colors.editor_bg)
                    .child(note),
            )
    }

    fn number_color(&self, row: usize) -> Hsla {
        if self.is_cursor(row) {
            self.colors.text
        } else {
            self.colors.line_number
        }
    }

    /// The width of a gutter's number cell.
    fn gutter_width(&self) -> f32 {
        if self.show_numbers {
            self.number_width
        } else {
            BARE_GUTTER_WIDTH * self.code_scale
        }
    }

    /// `element` made a gutter of row `row`: a press selects the row (shift
    /// extends the selection) and a drag carries it over the rows below or
    /// above, as row selection always has.
    pub(crate) fn gutter<E: InteractiveElement + Styled>(&self, element: E, row: usize) -> E {
        let view_down = self.view.clone();
        let view_drag = self.view.clone();
        element
            .cursor(CursorStyle::Arrow)
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                    let shift = event.modifiers.shift;
                    view_down
                        .update(cx, |this, cx| this.begin_mouse_selection(row, shift, cx))
                        .ok();
                },
            )
            .on_mouse_move(
                move |event: &MouseMoveEvent, _: &mut Window, cx: &mut App| {
                    if event.dragging() {
                        view_drag
                            .update(cx, |this, cx| this.extend_mouse_selection(row, cx))
                            .ok();
                    }
                },
            )
    }

    /// `element`, opening the context menu on a right-click on row `row`.
    pub(crate) fn with_context_menu<E: InteractiveElement>(&self, element: E, row: usize) -> E {
        let view = self.view.clone();
        element.on_mouse_down(
            MouseButton::Right,
            move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| {
                    this.deploy_context_menu(event.position, Some(row), cx)
                })
                .ok();
            },
        )
    }

    /// A number cell of the gutter, its number level with the first line of
    /// the row however tall the row is.
    fn number_cell(&self, number: SharedString, row: usize, background: Hsla) -> Div {
        div()
            .w(px(self.gutter_width()))
            .flex_shrink_0()
            .bg(background)
            .text_size(self.code_font_size)
            .font(self.code_font.clone())
            .text_color(self.number_color(row))
            .child(
                div()
                    .h(px(self.row_height))
                    .flex()
                    .items_center()
                    .justify_end()
                    .pr(px(6.))
                    .when(self.show_numbers, |cell| cell.child(number)),
            )
    }

    /// The runs a line's drawn text is shaped in: the code font — not the
    /// window's interface font, which `window.text_style()` carries — at the
    /// code size, in `color`, with the line's colour runs from `palette` over
    /// it.
    pub(crate) fn code_runs(
        &self,
        line: &StyledLine,
        palette: &[HighlightStyle],
        color: Hsla,
        window: &Window,
    ) -> Vec<TextRun> {
        let style = code_text_style(
            window.text_style(),
            &self.code_font,
            self.code_font_size,
            color,
            px(self.row_height),
        );
        let text = line.drawn();
        // An empty text with runs makes gpui panic, which a word diff of a
        // whitespace-only line could otherwise produce.
        if text.is_empty() {
            return Vec::new();
        }
        text_runs(text.len(), &style, line.spans.runs(palette))
    }

    /// The text of a line, selectable as the run `key`. The selection is
    /// made on what is drawn; a copy maps it back to the line's own text.
    pub(crate) fn code(
        &self,
        key: TextKey,
        line: &StyledLine,
        palette: &[HighlightStyle],
        color: Hsla,
        window: &Window,
    ) -> AnyElement {
        let drawn = line.drawn().clone();
        // The layout reads `window.text_style()` — the element's own style,
        // not the runs — for the font size, white space and line height, so
        // the column around this sets the code size and the wrapper below
        // the rest.
        let styled =
            StyledText::new(drawn.clone()).with_runs(self.code_runs(line, palette, color, window));
        let text = SelectableText::styled(
            key,
            self.selection.clone(),
            drawn,
            styled,
            Separator::Line,
            self.selection_colors,
        )
        .fill_width(self.wrap);
        let wrapper = div().line_height(px(self.row_height));
        if self.wrap {
            // `overflow_hidden` gives the text a definite width to wrap at
            // inside a flex row.
            wrapper.overflow_hidden().whitespace_normal().child(text)
        } else {
            wrapper.flex_grow(1.).whitespace_nowrap().child(text)
        }
        .into_any_element()
    }

    /// The note after a line whose ending differs from the line it pairs
    /// with: a change of line ending alone is otherwise invisible.
    fn ending_note(line: &StyledLine) -> Option<AnyElement> {
        let label = match line.eol? {
            LineEnding::CrLf => t!("diff.eol.crlf"),
            LineEnding::Lf => t!("diff.eol.lf"),
            LineEnding::None => return None,
        };
        Some(
            div()
                .flex_shrink_0()
                .ml(px(8.))
                .child(
                    Label::new(label)
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                )
                .into_any_element(),
        )
    }

    /// The code column of a row: the selectable text, and after it the note
    /// on a changed line ending. The note on a cut-short line follows too when
    /// lines wrap; unwrapped, the caller pins it to the edge of the pane.
    fn code_column(
        &self,
        key: TextKey,
        line: &StyledLine,
        color: Hsla,
        note: Option<AnyElement>,
        window: &Window,
    ) -> Div {
        let code = self.code(key, line, &self.palette, color, window);
        let ending = Self::ending_note(line);
        let column = div()
            .flex_1()
            .min_w_0()
            .pl(px(6.))
            .text_size(self.code_font_size)
            .font(self.code_font.clone())
            .text_color(color);
        if self.wrap {
            let text = match ending {
                Some(ending) => div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .child(div().min_w_0().child(code))
                    .child(ending),
                None => div().child(code),
            };
            return column
                .child(text)
                .children(note.map(|note| div().flex().ml(px(8.)).child(note)));
        }
        let column = column.h_flex().h_full().pr(px(12.));
        match ending {
            // The text takes only its own width, so the note comes right
            // after it.
            Some(ending) => column
                .child(div().flex_shrink_0().flex().child(code))
                .child(ending),
            None => column.child(code),
        }
    }

    /// A hunk's header row, shared by the unified and side-by-side layouts:
    /// its range and context, and a button per operation the content offers.
    fn hunk_header(
        &self,
        row: usize,
        header: &str,
        context_name: &str,
        hunk_index: usize,
        id_prefix: &'static str,
    ) -> AnyElement {
        let colors = self.colors;
        let line_range: SharedString = DiffViewer::extract_line_range(header).into();
        let header_row = div()
            .id(ElementId::NamedInteger(
                SharedString::from(format!("{id_prefix}-header")),
                row as u64,
            ))
            .h_flex()
            .h(px(self.row_height))
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .pl(px(8.))
            // Clear of the scrollbar over the rows' edge.
            .pr(px(14.))
            .gap(px(8.))
            .bg(self.background(colors.hunk_header_bg, row))
            .border_t_1()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(self.code_font_size)
                    .font(self.code_font.clone())
                    .text_color(colors.placeholder)
                    .child(line_range),
            )
            .child(if context_name.is_empty() {
                div().flex_1().min_w_0()
            } else {
                div().flex_1().min_w_0().overflow_hidden().child(
                    Label::new(SharedString::from(context_name.to_string()))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                )
            })
            .child(hunk_action_group(
                &self.view,
                self.hunk_operations,
                hunk_index,
                self.picked_lines
                    .as_ref()
                    .filter(|(hunks, _)| hunks.contains(&hunk_index))
                    .map(|(_, lines)| lines),
                id_prefix,
                self.hunk_action_colors,
                self.hunk_operations_blocked,
            ));
        // The whole header selects its hunk's row: it is all gutter.
        self.with_context_menu(self.gutter(header_row, row), row)
            .into_any_element()
    }

    /// The row of git's "\ No newline at end of file", in muted italics.
    fn no_newline_label() -> AnyElement {
        div()
            .pl(px(6.))
            .child(
                Label::new(t!("diff.no_newline"))
                    .size(LabelSize::XSmall)
                    .color(Color::Placeholder)
                    .italic(),
            )
            .into_any_element()
    }

    /// The frame every line row starts from: its id, its background with the
    /// selection and cursor laid over, a hover tint, and its height. A
    /// wrapped row is at least one line tall and grows; the columns inside it
    /// stretch to its height.
    fn line_row(&self, id: &'static str, row: usize, background: Hsla) -> gpui::Stateful<Div> {
        let hover_bg = background.blend(self.colors.row_hover_bg);
        let selecting_text = self.selecting_text;
        let element = self.with_context_menu(
            div()
                .id(ElementId::NamedInteger(id.into(), row as u64))
                .w_full()
                .flex()
                .flex_row()
                .bg(background)
                .when(!selecting_text, |row| {
                    row.hover(move |style| style.bg(hover_bg))
                }),
            row,
        );
        if self.wrap {
            element.flex_shrink_0().min_h(px(self.row_height))
        } else {
            element.h(px(self.row_height))
        }
    }

    /// A row of the unified layout.
    pub(crate) fn unified_row(
        &self,
        row: usize,
        display: &DisplayRow,
        window: &Window,
    ) -> AnyElement {
        let colors = self.colors;
        let piece;
        let (old_num, new_num, line, kind, note, is_piece) = match display {
            DisplayRow::HunkHeader {
                header,
                context_name,
                hunk_index,
            } => return self.hunk_header(row, header, context_name, *hunk_index, "hunk"),
            DisplayRow::Line {
                old_num,
                new_num,
                styled,
                kind,
            } => (
                *old_num,
                *new_num,
                styled,
                *kind,
                DiffViewer::line_note(
                    &self.view,
                    &self.expanded_lines,
                    "diff-long-line",
                    row,
                    styled,
                ),
                false,
            ),
            // A piece of a line shown whole: a line row with no numbers, no
            // sign and no note.
            DisplayRow::Continuation { text, kind, .. } => {
                piece = StyledLine::plain(text.clone());
                (None, None, &piece, *kind, None, true)
            }
            DisplayRow::NoNewline { kind } => {
                let (_, _, line_bg, gutter_bg) = self.unified_kind_colors(*kind);
                return self
                    .line_row("diff-no-newline", row, self.background(line_bg, row))
                    .child(self.unified_gutter(row, None, None, "", colors.text, gutter_bg))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .child(Self::no_newline_label()),
                    )
                    .into_any_element();
            }
        };
        let (sign, text_color, line_bg, gutter_bg) = self.unified_kind_colors(kind);
        let sign = if is_piece { "" } else { sign };
        let (note, pinned) = if self.wrap {
            (note, None)
        } else {
            (None, note)
        };
        self.line_row("diff-line", row, self.background(line_bg, row))
            .relative()
            .child(self.unified_gutter(row, old_num, new_num, sign, text_color, gutter_bg))
            .child(self.code_column(
                TextKey::new(UNIFIED_SCOPE, row as u32),
                line,
                text_color,
                note,
                window,
            ))
            .children(pinned.map(|note| self.pinned_note(note)))
            .into_any_element()
    }

    /// The sign, text colour, line background and gutter background of a
    /// unified line of `kind`.
    fn unified_kind_colors(&self, kind: DisplayLineKind) -> (&'static str, Hsla, Hsla, Hsla) {
        let colors = self.colors;
        match kind {
            DisplayLineKind::Context => (" ", colors.text, colors.editor_bg, colors.gutter_bg),
            DisplayLineKind::Addition => (
                "+",
                colors.vc_added,
                colors.added_line_bg,
                colors.added_gutter_bg,
            ),
            DisplayLineKind::Deletion => (
                "-",
                colors.vc_deleted,
                colors.deleted_line_bg,
                colors.deleted_gutter_bg,
            ),
        }
    }

    /// The unified gutter: the old and new numbers, when shown, and the sign.
    fn unified_gutter(
        &self,
        row: usize,
        old_num: Option<usize>,
        new_num: Option<usize>,
        sign: &'static str,
        sign_color: Hsla,
        background: Hsla,
    ) -> Div {
        let sign_cell = div()
            .w(px(SIGN_WIDTH * self.code_scale))
            .flex_shrink_0()
            .h(px(self.row_height))
            .flex()
            .items_center()
            .justify_center()
            .text_size(self.code_font_size)
            .font(self.code_font.clone())
            .font_weight(FontWeight::BOLD)
            .text_color(sign_color)
            .child(SharedString::from(sign));
        let gutter = div().flex().flex_row().flex_shrink_0().bg(background);
        let gutter = if self.show_numbers {
            gutter
                .child(self.number_cell(line_number_label(old_num), row, background))
                .child(
                    self.number_cell(line_number_label(new_num), row, background)
                        .border_r_1()
                        .border_color(self.colors.border_variant),
                )
        } else {
            gutter
        };
        self.gutter(
            gutter
                .relative()
                .child(sign_cell)
                .children(self.selection_bar(row)),
            row,
        )
    }

    /// A row of the side-by-side layout.
    pub(crate) fn split_row(
        &self,
        row: usize,
        display: &SideBySideRow,
        window: &Window,
    ) -> AnyElement {
        let (left_piece, right_piece);
        let (left_num, left_line, left_kind, right_num, right_line, right_kind, is_piece) =
            match display {
                SideBySideRow::HunkHeader {
                    header,
                    context_name,
                    hunk_index,
                } => return self.hunk_header(row, header, context_name, *hunk_index, "sbs-hunk"),
                SideBySideRow::Pair {
                    left_num,
                    left_styled,
                    left_kind,
                    right_num,
                    right_styled,
                    right_kind,
                } => (
                    *left_num,
                    left_styled,
                    *left_kind,
                    *right_num,
                    right_styled,
                    *right_kind,
                    false,
                ),
                // Pieces of a line shown whole: a pair row with no numbers
                // and no notes.
                SideBySideRow::Continuation {
                    left,
                    left_kind,
                    right,
                    right_kind,
                    ..
                } => {
                    left_piece = StyledLine::plain(left.clone());
                    right_piece = StyledLine::plain(right.clone());
                    (
                        None,
                        &left_piece,
                        *left_kind,
                        None,
                        &right_piece,
                        *right_kind,
                        true,
                    )
                }
                SideBySideRow::NoNewline { left, right } => {
                    return self.split_no_newline_row(row, *left, *right);
                }
            };
        let left_note = (!is_piece)
            .then(|| {
                DiffViewer::line_note(
                    &self.view,
                    &self.expanded_lines,
                    "sbs-left-long-line",
                    row,
                    left_line,
                )
            })
            .flatten();
        // The two sides of a context row are one line: its note goes on the
        // left alone.
        let right_note = (!is_piece && right_kind != SideBySideLineKind::Context)
            .then(|| {
                DiffViewer::line_note(
                    &self.view,
                    &self.expanded_lines,
                    "sbs-right-long-line",
                    row,
                    right_line,
                )
            })
            .flatten();
        let left = self.split_column(
            row,
            SplitSide {
                id: "sbs-left",
                scope: OLD_SCOPE,
                number: left_num,
                line: left_line,
                kind: left_kind,
                note: left_note,
            },
            window,
        );
        let right = self.split_column(
            row,
            SplitSide {
                id: "sbs-right",
                scope: NEW_SCOPE,
                number: right_num,
                line: right_line,
                kind: right_kind,
                note: right_note,
            },
            window,
        );
        let divider = div()
            .w(px(2.))
            .flex_shrink_0()
            .bg(self.colors.border_variant);
        let element = self.with_context_menu(
            div()
                .id(ElementId::NamedInteger("sbs-line".into(), row as u64))
                .w_full()
                .flex()
                .flex_row(),
            row,
        );
        let element = if self.wrap {
            element.flex_shrink_0().min_h(px(self.row_height))
        } else {
            element.h(px(self.row_height))
        };
        element
            .child(left)
            .child(divider)
            .child(right)
            .into_any_element()
    }

    /// The background, gutter background and text colour of a side-by-side
    /// column of `kind`.
    fn split_kind_colors(&self, kind: SideBySideLineKind) -> (Hsla, Hsla, Hsla) {
        let colors = self.colors;
        match kind {
            SideBySideLineKind::Context => (colors.editor_bg, colors.gutter_bg, colors.text),
            SideBySideLineKind::Deletion => (
                colors.deleted_line_bg,
                colors.deleted_gutter_bg,
                colors.vc_deleted,
            ),
            SideBySideLineKind::Addition => (
                colors.added_line_bg,
                colors.added_gutter_bg,
                colors.vc_added,
            ),
            SideBySideLineKind::Empty => {
                (colors.empty_fill_bg, colors.gutter_bg, colors.placeholder)
            }
        }
    }

    /// One side of a side-by-side row: its gutter and its code. An empty side
    /// has no text to select.
    fn split_column(&self, row: usize, side: SplitSide<'_>, window: &Window) -> AnyElement {
        let SplitSide {
            id,
            scope,
            number,
            line,
            kind,
            note,
        } = side;
        let (background, gutter_bg, text_color) = self.split_kind_colors(kind);
        let gutter = self.gutter(
            self.number_cell(line_number_label(number), row, gutter_bg)
                .relative()
                .border_r_1()
                .border_color(self.colors.border_variant)
                .children(self.selection_bar(row)),
            row,
        );
        let (note, pinned) = if self.wrap {
            (note, None)
        } else {
            (None, note)
        };
        let code: AnyElement = if kind == SideBySideLineKind::Empty {
            div().flex_1().min_w_0().into_any_element()
        } else {
            self.code_column(
                TextKey::new(scope, row as u32),
                line,
                text_color,
                note,
                window,
            )
            .into_any_element()
        };
        let code = match &self.shared_scroll {
            // Unwrapped, each side's text scrolls inside its own column, and
            // both columns of every row share one horizontal offset.
            Some(shared) if !self.wrap => div()
                .id(ElementId::NamedInteger(id.into(), row as u64))
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_x_scroll()
                .track_scroll(&shared.handle)
                .child(
                    div()
                        .min_w(shared.content_width)
                        .h_full()
                        .flex()
                        .flex_row()
                        .child(code),
                )
                .into_any_element(),
            _ => code,
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .relative()
            .bg(self.background(background, row))
            .child(gutter)
            .child(code)
            .children(pinned.map(|note| self.pinned_note(note)))
            .into_any_element()
    }

    /// The no-newline note under a side-by-side block, on the sides it is
    /// about.
    fn split_no_newline_row(&self, row: usize, left: bool, right: bool) -> AnyElement {
        let column = |shown: bool| {
            let gutter = self.gutter(
                self.number_cell(SharedString::default(), row, self.colors.gutter_bg)
                    .border_r_1()
                    .border_color(self.colors.border_variant),
                row,
            );
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .bg(self.background(self.colors.editor_bg, row))
                .child(gutter)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .when(shown, |cell| cell.child(Self::no_newline_label())),
                )
        };
        div()
            .id(ElementId::NamedInteger("sbs-no-newline".into(), row as u64))
            .w_full()
            .h(px(self.row_height))
            .flex()
            .flex_row()
            .child(column(left))
            .child(
                div()
                    .w(px(2.))
                    .flex_shrink_0()
                    .bg(self.colors.border_variant),
            )
            .child(column(right))
            .into_any_element()
    }

    /// A row of the conflict view.
    pub(crate) fn three_way_row(
        &self,
        row: usize,
        display: &ThreeWayRow,
        window: &Window,
    ) -> AnyElement {
        let colors = self.colors;
        let pieces: [StyledLine; 3];
        let (columns, is_piece) = match display {
            ThreeWayRow::HunkHeader {
                conflict_index,
                conflict_count,
                detail,
                choice,
                allow_both,
                deletes,
            } => {
                return self.three_way_header(
                    row,
                    (*conflict_index, *conflict_count),
                    detail.label(),
                    *choice,
                    *allow_both,
                    *deletes,
                )
            }
            ThreeWayRow::Triple {
                left_num,
                left_styled,
                left_kind,
                mid_num,
                mid_styled,
                mid_kind,
                right_num,
                right_styled,
                right_kind,
            } => (
                [
                    (*left_num, left_styled, *left_kind),
                    (*mid_num, mid_styled, *mid_kind),
                    (*right_num, right_styled, *right_kind),
                ],
                false,
            ),
            // Pieces of lines shown whole: a row with no numbers and no
            // notes.
            ThreeWayRow::Continuation { texts, kinds, .. } => {
                pieces = texts.clone().map(StyledLine::plain);
                (
                    [
                        (None, &pieces[0], kinds[0]),
                        (None, &pieces[1], kinds[1]),
                        (None, &pieces[2], kinds[2]),
                    ],
                    true,
                )
            }
        };
        let sides: [(&'static str, u64); 3] = [
            ("tw-left", OLD_SCOPE),
            ("tw-mid", RESULT_SCOPE),
            ("tw-right", INCOMING_SCOPE),
        ];
        let mut element = self.with_context_menu(
            div()
                .id(ElementId::NamedInteger("tw-row".into(), row as u64))
                .w_full()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .min_h(px(self.row_height)),
            row,
        );
        for (column, ((number, line, kind), (side, scope))) in
            columns.into_iter().zip(sides).enumerate()
        {
            let base = match kind {
                ThreeWayLineKind::Conflict | ThreeWayLineKind::Placeholder => {
                    colors.conflict_line_bg
                }
                ThreeWayLineKind::Resolved => colors.resolved_line_bg,
                ThreeWayLineKind::Unchanged => colors.editor_bg,
                ThreeWayLineKind::Empty => colors.empty_fill_bg,
            };
            let text_color = if kind == ThreeWayLineKind::Placeholder {
                colors.text_muted
            } else {
                colors.text
            };
            let note = if is_piece {
                None
            } else {
                DiffViewer::line_note(&self.view, &self.expanded_lines, side, row, line)
            };
            let gutter = self.gutter(
                div()
                    .w(px(self.code_scale
                        * if self.show_numbers {
                            CONFLICT_NUMBER_WIDTH
                        } else {
                            BARE_GUTTER_WIDTH
                        }))
                    .flex_shrink_0()
                    .relative()
                    .bg(match kind {
                        ThreeWayLineKind::Resolved => colors.added_gutter_bg,
                        ThreeWayLineKind::Conflict | ThreeWayLineKind::Placeholder => {
                            colors.conflict_gutter_bg
                        }
                        ThreeWayLineKind::Unchanged | ThreeWayLineKind::Empty => colors.gutter_bg,
                    })
                    .text_size(self.code_font_size)
                    .font(self.code_font.clone())
                    .text_color(self.number_color(row))
                    .child(
                        div()
                            .h(px(self.row_height))
                            .flex()
                            .items_center()
                            .justify_end()
                            .pr(px(6.))
                            .when(self.show_numbers, |cell| {
                                cell.child(line_number_label(number))
                            }),
                    )
                    .children(self.selection_bar(row)),
                row,
            );
            let code = self.code(
                TextKey::new(scope, row as u32),
                line,
                &self.three_way_palette,
                text_color,
                window,
            );
            let mut cell = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .gap(px(6.))
                .bg(self.background(base, row))
                .child(gutter)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(self.code_font_size)
                        .font(self.code_font.clone())
                        .text_color(text_color)
                        .child(code)
                        .children(note.map(|note| div().flex().ml(px(8.)).child(note))),
                );
            if column < 2 {
                cell = cell.border_r_1().border_color(colors.border_variant);
            }
            element = element.child(cell);
        }
        element.into_any_element()
    }

    /// A conflict's header row: which one it is, of how many, and the buttons
    /// that resolve it, with the side taken marked. `deletes` says whether the
    /// current and the incoming side are ones that deleted the file.
    fn three_way_header(
        &self,
        row: usize,
        (conflict_index, conflict_count): (usize, usize),
        detail: SharedString,
        choice: Option<ConflictChoice>,
        allow_both: bool,
        deletes: (bool, bool),
    ) -> AnyElement {
        let colors = self.colors;
        let resolved = choice.is_some();
        let choice_button = |id: &'static str,
                             label: SharedString,
                             tooltip: SharedString,
                             key: &'static str,
                             picks: Option<ConflictChoice>| {
            let view = self.view.clone();
            crate::segment(
                ElementId::NamedInteger(id.into(), conflict_index as u64),
                label,
                picks.is_some() && choice == picks,
            )
            .tooltip_fn(rgitui_ui::Tooltip::with_shortcut(tooltip, key))
            .on_click(move |_: &ClickEvent, _, cx| {
                view.update(cx, |this, cx| {
                    this.set_conflict_choice(conflict_index, picks, cx);
                })
                .ok();
            })
        };
        let side_button = |id, deletes: bool, label, tooltip, key, picks| {
            if deletes {
                choice_button(
                    id,
                    t!("diff.conflict.delete_file"),
                    t!("diff.conflict.delete_file.tooltip"),
                    key,
                    picks,
                )
            } else {
                choice_button(id, label, tooltip, key, picks)
            }
        };
        let choices = div()
            .h_flex()
            .flex_wrap()
            .min_w_0()
            .p_px()
            .gap_px()
            .rounded_medium()
            .border_1()
            .border_color(colors.border_variant)
            .bg(colors.editor_bg)
            .child(side_button(
                "tw-use-current",
                deletes.0,
                t!("diff.conflict.use_current"),
                t!("diff.conflict.use_current.tooltip"),
                "1",
                Some(ConflictChoice::Ours),
            ))
            .when(allow_both, |element| {
                element
                    .child(choice_button(
                        "tw-use-both-current",
                        t!("diff.conflict.both_current_first"),
                        t!("diff.conflict.both_current_first.tooltip"),
                        "B",
                        Some(ConflictChoice::BothOursFirst),
                    ))
                    .child(choice_button(
                        "tw-use-both-incoming",
                        t!("diff.conflict.both_incoming_first"),
                        t!("diff.conflict.both_incoming_first.tooltip"),
                        "Shift+B",
                        Some(ConflictChoice::BothTheirsFirst),
                    ))
            })
            .child(side_button(
                "tw-use-incoming",
                deletes.1,
                t!("diff.conflict.use_incoming"),
                t!("diff.conflict.use_incoming.tooltip"),
                "3",
                Some(ConflictChoice::Theirs),
            ));
        // Before the choices and always there, so it neither moves them nor
        // turns up under the pointer once one is made.
        let reset = div()
            .flex_none()
            .when(!resolved, |reset| reset.invisible())
            .child(choice_button(
                "tw-reset",
                t!("diff.conflict.reset"),
                t!("diff.conflict.reset.tooltip"),
                "0",
                None,
            ));
        let pressed = self.view.clone();
        let header_row = div()
            .id(ElementId::NamedInteger("tw-hunk-header".into(), row as u64))
            .flex()
            .flex_row()
            .flex_wrap()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .pl(px(8.))
            .pr(px(14.))
            .py(px(3.))
            .items_center()
            .gap_x(px(6.))
            .gap_y(px(2.))
            .bg(self.background(colors.hunk_header_bg, row))
            .border_t_1()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.))
                    .overflow_hidden()
                    .h_flex()
                    .gap(px(6.))
                    .child(
                        div().flex_none().child(
                            Label::new(t!(
                                "diff.conflict.header",
                                index = conflict_index + 1,
                                total = conflict_count
                            ))
                            .size(LabelSize::XSmall)
                            .weight(FontWeight::SEMIBOLD),
                        ),
                    )
                    .child(
                        div().min_w_0().child(
                            Label::new(detail)
                                .size(LabelSize::XSmall)
                                .color(if resolved {
                                    Color::Added
                                } else {
                                    Color::Conflict
                                })
                                .truncate(),
                        ),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .max_w_full()
                    .min_w_0()
                    .gap(px(4.))
                    // A press on the header moves the cursor to it; one on a
                    // button is for the button.
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        pressed.update(cx, |this, cx| this.focus(window, cx)).ok();
                    })
                    .child(reset)
                    .child(choices),
            );
        self.gutter(header_row, row).into_any_element()
    }
}
