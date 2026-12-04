//! How a line of code is drawn when that is not simply its text: tabs
//! expanded to the next tab stop, since gpui has no tab stops, and whitespace
//! marked with `·` and `→` when the reader asks for it.
//!
//! A line keeps its own text. What is drawn is kept beside it with a map
//! between the two, so a selection made on what is drawn copies — and stages
//! — the characters of the line itself.

use std::ops::Range;

use gpui::{HighlightStyle, SharedString};
use rgitui_settings::WhitespaceDisplay;

/// What a space is drawn as while whitespace is shown.
const SPACE_MARK: char = '\u{00B7}';
/// What a tab starts with while whitespace is shown.
const TAB_MARK: char = '\u{2192}';

/// How lines of code are drawn, apart from their colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TextLook {
    /// Columns from one tab stop to the next.
    pub tab_width: usize,
    pub whitespace: WhitespaceDisplay,
    /// The style whitespace marks are drawn in.
    pub marker: HighlightStyle,
}

impl Default for TextLook {
    fn default() -> Self {
        Self {
            tab_width: 4,
            whitespace: WhitespaceDisplay::Off,
            marker: HighlightStyle::default(),
        }
    }
}

/// One character of a line drawn as something else: a tab, or a marked
/// space. Both are a single byte of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Substitute {
    /// Where the character is in the line.
    real: usize,
    /// Where what is drawn for it starts in the drawn text, and its length.
    shown: usize,
    shown_len: usize,
    /// How much of what is drawn is a whitespace mark, at its start: a
    /// tab's padding after its arrow is plain space.
    mark_len: usize,
}

/// A line as it is drawn, when that differs from its text.
#[derive(Debug)]
pub(crate) struct ShownLine {
    pub text: SharedString,
    substitutes: Box<[Substitute]>,
}

impl ShownLine {
    /// `line` as `look` draws it, or `None` when it is drawn as it is.
    pub fn of(line: &str, look: &TextLook) -> Option<Self> {
        let has_tab = line.contains('\t');
        let marks_spaces = look.whitespace != WhitespaceDisplay::Off && line.contains(' ');
        if !has_tab && !marks_spaces {
            return None;
        }
        // Whitespace from here on is marked.
        let marked_from = match look.whitespace {
            WhitespaceDisplay::Off => line.len(),
            WhitespaceDisplay::Trailing => line.trim_end_matches([' ', '\t']).len(),
            WhitespaceDisplay::All => 0,
        };
        let tab_width = look.tab_width.max(1);
        let mut text = String::with_capacity(line.len() + line.len() / 4);
        let mut substitutes = Vec::new();
        let mut column = 0usize;
        for (ix, ch) in line.char_indices() {
            let marked = ix >= marked_from;
            match ch {
                '\t' => {
                    let width = tab_width - column % tab_width;
                    let shown = text.len();
                    let mark_len = if marked {
                        text.push(TAB_MARK);
                        TAB_MARK.len_utf8()
                    } else {
                        text.push(' ');
                        0
                    };
                    text.extend(std::iter::repeat_n(' ', width - 1));
                    substitutes.push(Substitute {
                        real: ix,
                        shown,
                        shown_len: text.len() - shown,
                        mark_len,
                    });
                    column += width;
                }
                ' ' if marked => {
                    let shown = text.len();
                    text.push(SPACE_MARK);
                    substitutes.push(Substitute {
                        real: ix,
                        shown,
                        shown_len: SPACE_MARK.len_utf8(),
                        mark_len: SPACE_MARK.len_utf8(),
                    });
                    column += 1;
                }
                _ => {
                    text.push(ch);
                    column += 1;
                }
            }
        }
        (!substitutes.is_empty()).then(|| Self {
            text: text.into(),
            substitutes: substitutes.into_boxed_slice(),
        })
    }

    /// Where byte `real` of the line is in the drawn text.
    pub fn to_shown(&self, real: usize) -> usize {
        let before = self.substitutes.partition_point(|sub| sub.real < real);
        match before.checked_sub(1).map(|ix| self.substitutes[ix]) {
            None => real,
            Some(sub) => sub.shown + sub.shown_len + (real - (sub.real + 1)),
        }
    }

    /// Where byte `shown` of the drawn text is in the line. A place inside
    /// what a tab or a mark is drawn as goes to the nearer side of the
    /// character it stands for.
    pub fn to_real(&self, shown: usize) -> usize {
        let at_or_before = self.substitutes.partition_point(|sub| sub.shown <= shown);
        match at_or_before.checked_sub(1).map(|ix| self.substitutes[ix]) {
            None => shown,
            Some(sub) => {
                let end = sub.shown + sub.shown_len;
                if shown < end {
                    if (shown - sub.shown) * 2 < sub.shown_len {
                        sub.real
                    } else {
                        sub.real + 1
                    }
                } else {
                    sub.real + 1 + (shown - end)
                }
            }
        }
    }

    /// `highlights` of the line moved onto the drawn text, with the
    /// whitespace marks drawn in `marker`'s colour over them.
    pub fn decorate(
        &self,
        highlights: &[(Range<usize>, HighlightStyle)],
        marker: HighlightStyle,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let moved: Vec<(Range<usize>, HighlightStyle)> = highlights
            .iter()
            .map(|(range, style)| (self.to_shown(range.start)..self.to_shown(range.end), *style))
            .filter(|(range, _)| range.start < range.end)
            .collect();
        let marks: Vec<Range<usize>> = self
            .substitutes
            .iter()
            .filter(|sub| sub.mark_len > 0)
            .map(|sub| sub.shown..sub.shown + sub.mark_len)
            .collect();
        overlay(moved, &marks, marker)
    }

    /// Bytes the drawn text and its map hold on the heap.
    pub fn heap_bytes(&self) -> usize {
        self.text.len() + size_of_val(&*self.substitutes)
    }
}

/// `base` — runs in order, not overlapping — with the colour of `marker`
/// laid over `marks`, keeping the rest of each run's style (a word-diff
/// background stays under a marked space). The result is in order and not
/// overlapping, as gpui requires.
pub(crate) fn overlay(
    base: Vec<(Range<usize>, HighlightStyle)>,
    marks: &[Range<usize>],
    marker: HighlightStyle,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if marks.is_empty() {
        return base;
    }
    // Every place a run or a mark starts or ends cuts the line into pieces
    // each wholly inside or wholly outside every run and mark.
    let mut cuts: Vec<usize> = base
        .iter()
        .map(|(range, _)| range)
        .chain(marks)
        .flat_map(|range| [range.start, range.end])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();

    let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(base.len() + marks.len());
    let (mut run, mut mark) = (0, 0);
    for pair in cuts.windows(2) {
        let piece = pair[0]..pair[1];
        while run < base.len() && base[run].0.end <= piece.start {
            run += 1;
        }
        while mark < marks.len() && marks[mark].end <= piece.start {
            mark += 1;
        }
        let under = base
            .get(run)
            .filter(|(range, _)| range.start <= piece.start)
            .map(|(_, style)| *style);
        let marked = marks
            .get(mark)
            .is_some_and(|range| range.start <= piece.start);
        let style = match (under, marked) {
            (under, true) => HighlightStyle {
                color: marker.color,
                ..under.unwrap_or_default()
            },
            (Some(style), false) => style,
            (None, false) => continue,
        };
        match out.last_mut() {
            Some((last, last_style)) if last.end == piece.start && *last_style == style => {
                last.end = piece.end;
            }
            _ => out.push((piece, style)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Hsla;

    fn look(tab_width: usize, whitespace: WhitespaceDisplay) -> TextLook {
        TextLook {
            tab_width,
            whitespace,
            marker: styled(0.5),
        }
    }

    fn styled(hue: f32) -> HighlightStyle {
        HighlightStyle {
            color: Some(Hsla {
                h: hue,
                s: 0.5,
                l: 0.5,
                a: 1.0,
            }),
            ..HighlightStyle::default()
        }
    }

    fn shown(line: &str, look: TextLook) -> String {
        ShownLine::of(line, &look).map_or(line.to_string(), |shown| shown.text.to_string())
    }

    #[test]
    fn a_line_without_tabs_or_marks_is_drawn_as_it_is() {
        assert!(ShownLine::of("let x = 1;", &look(4, WhitespaceDisplay::Off)).is_none());
        assert!(ShownLine::of("let", &look(4, WhitespaceDisplay::All)).is_none());
    }

    #[test]
    fn tabs_reach_the_next_stop() {
        let off = WhitespaceDisplay::Off;
        assert_eq!(shown("\tx", look(4, off)), "    x");
        assert_eq!(shown("ab\tx", look(4, off)), "ab  x");
        assert_eq!(shown("abcd\tx", look(4, off)), "abcd    x");
        assert_eq!(shown("a\tb\tc", look(2, off)), "a b c");
        assert_eq!(shown("\t\tx", look(8, off)), format!("{}x", " ".repeat(16)));
    }

    #[test]
    fn whitespace_marks_take_the_place_of_spaces_and_start_tabs() {
        // A tab one column from its stop is its arrow alone.
        assert_eq!(shown("a b\tc", look(4, WhitespaceDisplay::All)), "a·b→c");
        assert_eq!(shown("ab\tc", look(4, WhitespaceDisplay::All)), "ab→ c");
        // Only what follows the last character that is not whitespace.
        assert_eq!(
            shown("a b \t", look(4, WhitespaceDisplay::Trailing)),
            "a b·→   "
        );
        assert_eq!(shown("  ", look(4, WhitespaceDisplay::Trailing)), "··");
    }

    #[test]
    fn offsets_map_back_to_the_line_through_tabs_and_multibyte_text() {
        // `é` is two bytes and one column; the tab after it spans two columns.
        let line = "é\tx y z";
        let shown = ShownLine::of(line, &look(4, WhitespaceDisplay::All)).expect("changed");
        assert_eq!(shown.text.as_ref(), "é→  x·y·z");
        // Every character boundary of the line goes there and back.
        for (real, _) in line.char_indices().chain([(line.len(), ' ')]) {
            assert_eq!(shown.to_real(shown.to_shown(real)), real, "byte {real}");
        }
        // Inside a tab's run of spaces, the nearer side of the tab.
        let tab_start = shown.to_shown(2);
        assert_eq!(shown.to_real(tab_start + 1), 2);
        assert_eq!(shown.to_real(tab_start + TAB_MARK.len_utf8() + 1), 3);
        // A run over the whole of `x·y` stays over it.
        let x = line.find('x').expect("x");
        let after_y = line.find('y').expect("y") + 1;
        let drawn = &shown.text[shown.to_shown(x)..shown.to_shown(after_y)];
        assert_eq!(drawn, "x·y");
    }

    #[test]
    fn marks_are_coloured_over_the_runs_without_losing_their_background() {
        let line = "a b";
        let marker = look(4, WhitespaceDisplay::All);
        let shown = ShownLine::of(line, &marker).expect("changed");
        let mut word = styled(0.1);
        word.background_color = Some(Hsla::default());
        let runs = shown.decorate(&[(0..3, word)], marker.marker);
        let space = SPACE_MARK.len_utf8();
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0], (0..1, word));
        assert_eq!(runs[1].0, 1..1 + space);
        assert_eq!(runs[1].1.color, marker.marker.color);
        assert_eq!(runs[1].1.background_color, word.background_color);
        assert_eq!(runs[2], (1 + space..2 + space, word));
    }

    #[test]
    fn marks_outside_every_run_get_a_run_of_their_own() {
        let marks = vec![2..4, 6..7];
        let runs = overlay(vec![(0..1, styled(0.1))], &marks, styled(0.9));
        assert_eq!(
            runs,
            vec![
                (0..1, styled(0.1)),
                (2..4, styled(0.9)),
                (6..7, styled(0.9))
            ]
        );
        assert_eq!(
            overlay(vec![(0..5, styled(0.2))], &[], styled(0.9)).len(),
            1
        );
    }
}
