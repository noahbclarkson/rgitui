//! A line of text as the diff, conflict and whole-file views draw it: its
//! text, its colours, and whether it was cut short.
//!
//! Two things keep a row cheap however large its file is. A line longer than
//! [`MAX_LINE_BYTES`] is drawn only up to that point: gpui shapes, hashes and
//! walks every glyph of a row's text on every frame the row is laid out, so
//! one minified line of a megabyte would stall each frame it is in. And a
//! line's colours are short runs that index a palette of the few styles a file
//! uses, shared by every row that shows the line, instead of a full
//! `HighlightStyle` per token copied into each row.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use gpui::{HighlightStyle, SharedString};
use rgitui_git::LineEnding;

use crate::look::{ShownLine, TextLook};

/// A line longer than this is drawn cut short, with the rest a click away.
pub(crate) const MAX_LINE_BYTES: usize = 4000;

/// The size of the rows a line shown in full is broken into. Each is a row of
/// its own, so only the pieces on screen are shaped and painted.
pub(crate) const CHUNK_BYTES: usize = 2048;

/// The styles a set of rows is coloured with, each stored once.
pub(crate) type Palette = Arc<[HighlightStyle]>;

/// Collects the distinct styles of a set of rows while they are built.
#[derive(Default)]
pub(crate) struct PaletteBuilder {
    styles: Vec<HighlightStyle>,
    index: HashMap<HighlightStyle, u16>,
}

impl PaletteBuilder {
    /// The palette index of `style`, added if new. `None` once the palette is
    /// full, which no syntax theme comes near: a span without a style is drawn
    /// in the row's own colour.
    fn intern(&mut self, style: HighlightStyle) -> Option<u16> {
        if let Some(&index) = self.index.get(&style) {
            return Some(index);
        }
        let index = u16::try_from(self.styles.len()).ok()?;
        self.styles.push(style);
        self.index.insert(style, index);
        Some(index)
    }

    /// The runs of `highlights` against this palette. Runs that do not fit
    /// the compact form are dropped rather than drawn wrong.
    pub fn spans(&mut self, highlights: &[(Range<usize>, HighlightStyle)]) -> Spans {
        let spans: Vec<Span> = highlights
            .iter()
            .filter_map(|(range, style)| {
                let start = u32::try_from(range.start).ok()?;
                let len = u32::try_from(range.end.checked_sub(range.start)?)
                    .ok()
                    .filter(|len| *len > 0)?;
                let style = self.intern(*style)?;
                Some(Span { start, len, style })
            })
            .collect();
        Spans::from_vec(spans)
    }

    /// The palette as it stands, for rows built so far.
    pub fn finish(&self) -> Palette {
        Arc::from(self.styles.as_slice())
    }
}

/// One run of colour: bytes `start..start + len` of a line in palette style
/// `style`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub start: u32,
    pub len: u32,
    pub style: u16,
}

impl Span {
    pub fn range(self) -> Range<usize> {
        self.start as usize..(self.start + self.len) as usize
    }
}

/// A line's colour runs, in order and not overlapping. Cloning shares them.
#[derive(Clone, Default, Debug)]
pub(crate) struct Spans(Option<Arc<[Span]>>);

impl Spans {
    fn from_vec(spans: Vec<Span>) -> Self {
        if spans.is_empty() {
            Self(None)
        } else {
            Self(Some(Arc::from(spans)))
        }
    }

    pub fn as_slice(&self) -> &[Span] {
        self.0.as_deref().unwrap_or_default()
    }

    /// The runs as gpui draws them, styled from `palette`.
    pub fn runs<'a>(
        &'a self,
        palette: &'a [HighlightStyle],
    ) -> impl Iterator<Item = (Range<usize>, HighlightStyle)> + 'a {
        self.as_slice().iter().map(|span| {
            (
                span.range(),
                palette
                    .get(span.style as usize)
                    .copied()
                    .unwrap_or_default(),
            )
        })
    }

    /// The shared allocation, for accounting that charges it once.
    #[cfg(any(test, feature = "perf"))]
    pub fn shared(&self) -> Option<&Arc<[Span]>> {
        self.0.as_ref()
    }

    /// Bytes the runs occupy on the heap.
    pub fn heap_bytes(&self) -> usize {
        self.0
            .as_ref()
            .map_or(0, |spans| 2 * size_of::<usize>() + size_of_val(&**spans))
    }
}

/// Where the whole of a cut-short line can be read.
#[derive(Debug)]
pub(crate) enum FullLine {
    /// Line `line` of hunk `hunk` of the diff on screen. The diff holds the
    /// text already, so the row does not keep a second copy.
    Diff { hunk: u32, line: u32 },
    /// A line the view keeps no other copy of: one side of a conflict, or a
    /// line of the whole file. `id` tells lines apart for showing them whole.
    Text { id: u32, text: SharedString },
}

/// Identifies a cut-short line for showing it whole. A line shown in more than
/// one layout has the same key in each, so it stays whole across a switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LineKey {
    Diff { hunk: u32, line: u32 },
    Text(u32),
}

/// What a cut-short line left out.
#[derive(Debug)]
pub(crate) struct Clipped {
    /// Bytes of the line past the part drawn.
    pub hidden_bytes: usize,
    pub full: FullLine,
}

impl Clipped {
    pub fn key(&self) -> LineKey {
        match self.full {
            FullLine::Diff { hunk, line } => LineKey::Diff { hunk, line },
            FullLine::Text { id, .. } => LineKey::Text(id),
        }
    }
}

/// A line ready to draw.
#[derive(Clone, Default, Debug)]
pub(crate) struct StyledLine {
    /// The line's text: the whole line, or its first [`MAX_LINE_BYTES`].
    pub text: SharedString,
    /// What is drawn for `text`, when that differs from it: tabs expanded,
    /// whitespace marked.
    pub shown: Option<Arc<ShownLine>>,
    /// Colour runs over what is drawn.
    pub spans: Spans,
    /// Set when `text` is only the start of the line.
    pub clip: Option<Arc<Clipped>>,
    /// How the line ends, shown when the line it replaces or is replaced by
    /// ends differently: an otherwise identical pair of lines then says why
    /// it is a change.
    pub eol: Option<LineEnding>,
}

impl StyledLine {
    pub fn plain(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// A line without colours, cut short if it is too long to draw. `full`
    /// says where the whole of it is kept, and is asked only when it was cut.
    pub fn plain_clipped(line: &str, full: impl FnOnce() -> FullLine) -> Self {
        let (shown, hidden_bytes) = clip(line);
        Self {
            text: SharedString::from(shown),
            shown: None,
            spans: Spans::default(),
            clip: (hidden_bytes > 0).then(|| {
                Arc::new(Clipped {
                    hidden_bytes,
                    full: full(),
                })
            }),
            eol: None,
        }
    }

    /// The line drawn the way `look` draws lines, its whitespace marks
    /// coloured from `palette`. For a line with no colours of its own.
    pub fn with_look(mut self, look: &TextLook, palette: &mut PaletteBuilder) -> Self {
        self.shown = ShownLine::of(&self.text, look).map(Arc::new);
        if let Some(shown) = &self.shown {
            self.spans = palette.spans(&shown.decorate(&[], look.marker));
        }
        self
    }

    /// Colour the line with `highlights`, byte ranges of its text.
    pub fn set_highlights(
        &mut self,
        highlights: &[(Range<usize>, HighlightStyle)],
        look: &TextLook,
        palette: &mut PaletteBuilder,
    ) {
        self.spans = match &self.shown {
            Some(shown) => palette.spans(&shown.decorate(highlights, look.marker)),
            None => palette.spans(highlights),
        };
    }

    /// What is drawn for the line.
    pub fn drawn(&self) -> &SharedString {
        self.shown.as_ref().map_or(&self.text, |shown| &shown.text)
    }

    /// Where byte `offset` of what is drawn is in the line's text.
    pub fn text_offset(&self, offset: usize) -> usize {
        self.shown
            .as_ref()
            .map_or(offset, |shown| shown.to_real(offset))
    }

    /// Bytes of the line not drawn.
    pub fn hidden_bytes(&self) -> usize {
        self.clip.as_ref().map_or(0, |clip| clip.hidden_bytes)
    }

    /// Bytes the line owns on the heap, counting text and runs that may be
    /// shared with other rows as its own: an upper bound for cache budgets.
    pub fn heap_bytes(&self) -> usize {
        let text = if self.text.len() > 23 {
            self.text.len()
        } else {
            0
        };
        let clip = self.clip.as_ref().map_or(0, |clip| {
            size_of::<Clipped>()
                + match &clip.full {
                    FullLine::Text { text, .. } => text.len(),
                    FullLine::Diff { .. } => 0,
                }
        });
        let shown = self.shown.as_ref().map_or(0, |shown| shown.heap_bytes());
        text + shown + self.spans.heap_bytes() + clip
    }
}

/// A line while it is being prepared: its colours still as full styles, so
/// word-level changes can be laid over the syntax colours, before
/// [`DraftLine::finish`] turns them into palette runs.
pub(crate) struct DraftLine {
    pub text: SharedString,
    pub highlights: Vec<(Range<usize>, HighlightStyle)>,
    pub clip: Option<Arc<Clipped>>,
    pub eol: Option<LineEnding>,
}

impl DraftLine {
    #[cfg(test)]
    pub fn plain(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            highlights: Vec::new(),
            clip: None,
            eol: None,
        }
    }

    pub fn is_clipped(&self) -> bool {
        self.clip.is_some()
    }

    /// The line ready to draw the way `look` draws lines, its colours as
    /// runs of `palette`.
    pub fn finish(self, palette: &mut PaletteBuilder, look: &TextLook) -> StyledLine {
        let mut line = StyledLine {
            shown: ShownLine::of(&self.text, look).map(Arc::new),
            text: self.text,
            spans: Spans::default(),
            clip: self.clip,
            eol: self.eol,
        };
        line.set_highlights(&self.highlights, look, palette);
        line
    }

    /// Merge word-level highlight spans into the existing highlights list.
    /// `deletion_spans` are byte ranges of deleted words (highlighted red).
    /// `addition_spans` are byte ranges of inserted words (highlighted green).
    ///
    /// Spans are clipped to `self.text.len()` and then merged into the
    /// existing (sorted, non-overlapping) syntect highlights.  GPUI's
    /// `compute_runs` requires the final list to be sorted by position and
    /// non-overlapping; simply appending would violate that invariant when
    /// syntect already covers the full text, causing a panic.
    ///
    /// For overlapping regions the syntect foreground colour is preserved
    /// alongside the word-level background colour.
    pub fn apply_word_highlights(
        &mut self,
        deletion_spans: Vec<Range<usize>>,
        addition_spans: Vec<Range<usize>>,
        deleted_word_bg: HighlightStyle,
        added_word_bg: HighlightStyle,
    ) {
        let text_len = self.text.len();
        if text_len == 0 {
            return;
        }

        // Collect all word spans with their styles, clipped to text bounds.
        let mut word_spans: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        for span in deletion_spans {
            let start = span.start.min(text_len);
            let end = span.end.min(text_len);
            if start < end {
                word_spans.push((start..end, deleted_word_bg));
            }
        }
        for span in addition_spans {
            let start = span.start.min(text_len);
            let end = span.end.min(text_len);
            if start < end {
                word_spans.push((start..end, added_word_bg));
            }
        }

        if word_spans.is_empty() {
            return;
        }

        word_spans.sort_by_key(|s| s.0.start);

        if self.highlights.is_empty() {
            // No existing syntax highlights — use word spans directly.
            self.highlights = word_spans;
            return;
        }

        // Merge word spans into existing syntect highlights by splitting
        // syntect spans at word-span boundaries and combining styles for
        // overlapping regions.
        let existing = std::mem::take(&mut self.highlights);
        let mut merged: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        let mut wi = 0;

        for (syn_range, syn_style) in &existing {
            let mut pos = syn_range.start;

            while pos < syn_range.end {
                // Advance past word spans already fully consumed.
                while wi < word_spans.len() && word_spans[wi].0.end <= pos {
                    wi += 1;
                }

                if wi >= word_spans.len() || word_spans[wi].0.start >= syn_range.end {
                    // No more word spans overlap this remainder.
                    merged.push((pos..syn_range.end, *syn_style));
                    break;
                }

                let (ref w_range, w_style) = word_spans[wi];

                if w_range.start > pos {
                    // Syntect-only gap before the word span.
                    let gap_end = w_range.start.min(syn_range.end);
                    merged.push((pos..gap_end, *syn_style));
                    pos = gap_end;
                } else {
                    // Overlap: combine syntect style with word background.
                    let overlap_end = w_range.end.min(syn_range.end);
                    let mut combined = *syn_style;
                    if w_style.background_color.is_some() {
                        combined.background_color = w_style.background_color;
                    }
                    if w_style.color.is_some() {
                        combined.color = w_style.color;
                    }
                    merged.push((pos..overlap_end, combined));
                    pos = overlap_end;
                }
            }
        }

        self.highlights = merged;
    }
}

/// Where `line` has to be cut to draw it: the last character boundary at or
/// before [`MAX_LINE_BYTES`], or `None` when the whole line can be drawn.
pub(crate) fn clip_point(line: &str) -> Option<usize> {
    if line.len() <= MAX_LINE_BYTES {
        return None;
    }
    let mut end = MAX_LINE_BYTES;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    Some(end)
}

/// The part of `line` that is drawn, and how many bytes of it are not.
pub(crate) fn clip(line: &str) -> (&str, usize) {
    match clip_point(line) {
        Some(end) => (&line[..end], line.len() - end),
        None => (line, 0),
    }
}

/// `text` in consecutive pieces of at most [`CHUNK_BYTES`], each ending on a
/// character boundary.
pub(crate) fn chunk_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::with_capacity(text.len().div_ceil(CHUNK_BYTES));
    let mut start = 0;
    while start < text.len() {
        let mut end = (start + CHUNK_BYTES).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        ranges.push(start..end);
        start = end;
    }
    ranges
}

/// The rest of a cut-short line after the part its row draws, as the pieces
/// the rows below it show when the line is shown whole. `full` is the whole
/// line and `shown` the length of the part already drawn.
pub(crate) fn continuation_pieces(full: &str, shown: usize) -> Vec<SharedString> {
    let Some(rest) = full.get(shown..) else {
        return Vec::new();
    };
    chunk_ranges(rest)
        .into_iter()
        .map(|range| SharedString::from(&rest[range]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Hsla;

    fn coloured(hue: f32) -> HighlightStyle {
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

    #[test]
    fn a_short_line_is_not_cut() {
        assert_eq!(clip_point("let x = 1;"), None);
        assert_eq!(clip(&"a".repeat(MAX_LINE_BYTES)).1, 0);
    }

    #[test]
    fn a_long_line_is_cut_on_a_character_boundary() {
        // Two-byte characters put the limit in the middle of one.
        let line = "é".repeat(MAX_LINE_BYTES);
        let (shown, hidden) = clip(&line);
        assert!(shown.len() <= MAX_LINE_BYTES);
        assert!(line.is_char_boundary(shown.len()));
        assert_eq!(shown.len() + hidden, line.len());
    }

    #[test]
    fn chunks_cover_the_text_in_order_on_character_boundaries() {
        let text = format!("{}{}", "ab".repeat(CHUNK_BYTES), "日本".repeat(CHUNK_BYTES));
        let ranges = chunk_ranges(&text);
        assert_eq!(ranges.first().map(|range| range.start), Some(0));
        assert_eq!(ranges.last().map(|range| range.end), Some(text.len()));
        for pair in ranges.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        for range in &ranges {
            assert!(range.len() <= CHUNK_BYTES && !range.is_empty());
            assert!(text.is_char_boundary(range.start) && text.is_char_boundary(range.end));
        }
        assert!(chunk_ranges("").is_empty());
    }

    #[test]
    fn continuation_pieces_hold_exactly_what_the_row_leaves_out() {
        let line = "x".repeat(MAX_LINE_BYTES + 5 * CHUNK_BYTES + 7);
        let (shown, _) = clip(&line);
        let pieces = continuation_pieces(&line, shown.len());
        assert_eq!(pieces.len(), 6);
        let rebuilt: String = std::iter::once(shown)
            .chain(pieces.iter().map(|piece| piece.as_ref()))
            .collect();
        assert_eq!(rebuilt, line);
    }

    #[test]
    fn the_palette_stores_each_style_once_and_runs_draw_with_it() {
        let mut palette = PaletteBuilder::default();
        let first = palette.spans(&[(0..3, coloured(0.1)), (3..5, coloured(0.2))]);
        let second = palette.spans(&[(0..2, coloured(0.2)), (2..2, coloured(0.3))]);
        let styles = palette.finish();
        assert_eq!(styles.len(), 2, "an empty run adds nothing");
        assert_eq!(second.as_slice().len(), 1);
        let runs: Vec<_> = first.runs(&styles).collect();
        assert_eq!(runs, vec![(0..3, coloured(0.1)), (3..5, coloured(0.2))]);
    }

    #[test]
    fn a_run_is_a_fraction_of_the_size_of_a_full_style() {
        assert!(size_of::<Span>() * 8 <= size_of::<(Range<usize>, HighlightStyle)>());
    }

    #[test]
    fn a_line_without_colours_allocates_no_runs() {
        let mut palette = PaletteBuilder::default();
        let spans = palette.spans(&[]);
        assert!(spans.as_slice().is_empty());
        assert_eq!(spans.heap_bytes(), 0);
    }

    #[test]
    fn a_plain_line_records_what_it_left_out() {
        let line = "y".repeat(MAX_LINE_BYTES * 3);
        let styled = StyledLine::plain_clipped(&line, || FullLine::Text {
            id: 4,
            text: line.clone().into(),
        });
        assert_eq!(styled.text.len(), MAX_LINE_BYTES);
        assert_eq!(styled.hidden_bytes(), MAX_LINE_BYTES * 2);
        assert_eq!(
            styled.clip.as_ref().map(|clip| clip.key()),
            Some(LineKey::Text(4))
        );
        assert!(StyledLine::plain_clipped("short", || unreachable!())
            .clip
            .is_none());
    }
}
