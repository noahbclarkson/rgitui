//! The rows on screen once the reader has asked to see cut-short lines whole.
//!
//! The prepared rows hold one row per line, each line cut to what a frame can
//! afford to draw. Showing a line whole inserts the rest of it after its row
//! as rows of their own, a piece each, so the list virtualises them like any
//! other row: only the pieces on screen are shaped and painted.

use std::collections::HashSet;

use gpui::SharedString;
use rgitui_git::{DiffLine, FileDiff};

use crate::styled::{continuation_pieces, FullLine, LineKey, StyledLine};
use crate::{DisplayRow, SideBySideLineKind, SideBySideRow, ThreeWayRow};

/// The whole text of a cut-short line: from `diff` for a diff line, as the
/// line's trimmed text the row was cut from, or the text the row kept.
pub(crate) fn full_line_text<'a>(
    diff: Option<&'a FileDiff>,
    full: &'a FullLine,
) -> Option<&'a str> {
    match full {
        FullLine::Diff { hunk, line } => {
            let line = diff?.hunks.get(*hunk as usize)?.lines.get(*line as usize)?;
            match line {
                DiffLine::Context(text) | DiffLine::Addition(text) | DiffLine::Deletion(text) => {
                    Some(text.trim_end())
                }
            }
        }
        FullLine::Text { text, .. } => Some(text.as_ref()),
    }
}

/// The pieces to show below `line`: the rest of it when it was cut short and
/// is in `expanded`, nothing otherwise.
fn pieces(
    line: &StyledLine,
    expanded: &HashSet<LineKey>,
    diff: Option<&FileDiff>,
) -> Vec<SharedString> {
    let Some(clip) = &line.clip else {
        return Vec::new();
    };
    if !expanded.contains(&clip.key()) {
        return Vec::new();
    }
    full_line_text(diff, &clip.full)
        .map(|full| continuation_pieces(full, line.text.len()))
        .unwrap_or_default()
}

/// The unified rows with the lines in `expanded` shown whole.
pub(crate) fn unified(
    base: &[DisplayRow],
    expanded: &HashSet<LineKey>,
    diff: Option<&FileDiff>,
) -> Vec<DisplayRow> {
    let mut rows = Vec::with_capacity(base.len());
    for row in base {
        rows.push(row.clone());
        if let DisplayRow::Line { styled, kind, .. } = row {
            for (chunk, text) in pieces(styled, expanded, diff).into_iter().enumerate() {
                rows.push(DisplayRow::Continuation {
                    text,
                    kind: *kind,
                    chunk: chunk as u32,
                });
            }
        }
    }
    rows
}

/// The side-by-side rows with the lines in `expanded` shown whole. Each side
/// of a pair continues in its own column; the shorter one is left blank.
pub(crate) fn split(
    base: &[SideBySideRow],
    expanded: &HashSet<LineKey>,
    diff: Option<&FileDiff>,
) -> Vec<SideBySideRow> {
    let mut rows = Vec::with_capacity(base.len());
    for row in base {
        rows.push(row.clone());
        if let SideBySideRow::Pair {
            left_styled,
            left_kind,
            right_styled,
            right_kind,
            ..
        } = row
        {
            let left = pieces(left_styled, expanded, diff);
            let right = pieces(right_styled, expanded, diff);
            let side =
                |pieces: &[SharedString], index: usize, kind: SideBySideLineKind| match pieces
                    .get(index)
                {
                    Some(text) => (text.clone(), kind),
                    None => (SharedString::default(), SideBySideLineKind::Empty),
                };
            for chunk in 0..left.len().max(right.len()) {
                let (left, left_kind) = side(&left, chunk, *left_kind);
                let (right, right_kind) = side(&right, chunk, *right_kind);
                rows.push(SideBySideRow::Continuation {
                    left,
                    left_kind,
                    right,
                    right_kind,
                    chunk: chunk as u32,
                });
            }
        }
    }
    rows
}

/// The conflict rows with the lines in `expanded` shown whole.
pub(crate) fn three_way(
    base: &[ThreeWayRow],
    expanded: &HashSet<LineKey>,
    diff: Option<&FileDiff>,
) -> Vec<ThreeWayRow> {
    let mut rows = Vec::with_capacity(base.len());
    for row in base {
        rows.push(row.clone());
        if let ThreeWayRow::Triple {
            left_styled,
            left_kind,
            mid_styled,
            mid_kind,
            right_styled,
            right_kind,
            ..
        } = row
        {
            let columns = [
                pieces(left_styled, expanded, diff),
                pieces(mid_styled, expanded, diff),
                pieces(right_styled, expanded, diff),
            ];
            let count = columns.iter().map(Vec::len).max().unwrap_or(0);
            for chunk in 0..count {
                rows.push(ThreeWayRow::Continuation {
                    texts: [0, 1, 2]
                        .map(|column| columns[column].get(chunk).cloned().unwrap_or_default()),
                    kinds: [*left_kind, *mid_kind, *right_kind],
                    chunk: chunk as u32,
                });
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::styled::{clip, Clipped, CHUNK_BYTES, MAX_LINE_BYTES};
    use crate::DisplayLineKind;
    use std::sync::Arc;

    fn cut(line: &str, id: u32) -> StyledLine {
        let (shown, hidden_bytes) = clip(line);
        StyledLine {
            text: shown.to_string().into(),
            spans: Default::default(),
            clip: Some(Arc::new(Clipped {
                hidden_bytes,
                full: FullLine::Text {
                    id,
                    text: line.to_string().into(),
                },
            })),
        }
    }

    fn line_row(styled: StyledLine) -> DisplayRow {
        DisplayRow::Line {
            old_num: None,
            new_num: Some(1),
            styled,
            kind: DisplayLineKind::Addition,
        }
    }

    #[test]
    fn only_lines_asked_for_are_shown_whole() {
        let long = "z".repeat(MAX_LINE_BYTES + 3 * CHUNK_BYTES);
        let base = vec![
            line_row(cut(&long, 1)),
            line_row(StyledLine::plain("short")),
            line_row(cut(&long, 2)),
        ];
        let expanded = HashSet::from([LineKey::Text(2)]);
        let rows = unified(&base, &expanded, None);
        assert_eq!(rows.len(), 3 + 3);
        assert!(matches!(rows[2], DisplayRow::Line { .. }));
        let rebuilt: String = rows[3..]
            .iter()
            .map(|row| match row {
                DisplayRow::Continuation { text, .. } => text.to_string(),
                _ => panic!("the pieces follow their line"),
            })
            .collect();
        assert_eq!(rebuilt, long[MAX_LINE_BYTES..]);
        assert!(unified(&base, &HashSet::new(), None).len() == 3);
    }

    #[test]
    fn a_diff_line_is_read_whole_from_the_diff() {
        let text = format!("{}\n", "q".repeat(MAX_LINE_BYTES * 2));
        let diff = FileDiff {
            path: "a.min.js".into(),
            hunks: vec![rgitui_git::DiffHunk {
                old_start: 1,
                old_lines: 0,
                new_start: 1,
                new_lines: 1,
                header: String::new(),
                lines: vec![DiffLine::Addition(text.clone())],
            }],
            additions: 1,
            deletions: 0,
            kind: rgitui_git::FileChangeKind::Modified,
        };
        let full = FullLine::Diff { hunk: 0, line: 0 };
        assert_eq!(full_line_text(Some(&diff), &full), Some(text.trim_end()));
        assert_eq!(
            full_line_text(Some(&diff), &FullLine::Diff { hunk: 3, line: 0 }),
            None
        );
    }

    #[test]
    fn split_pieces_keep_each_side_in_its_own_column() {
        let left_line = "l".repeat(MAX_LINE_BYTES + 2 * CHUNK_BYTES);
        let right_line = "r".repeat(MAX_LINE_BYTES + CHUNK_BYTES);
        let base = vec![SideBySideRow::Pair {
            left_num: Some(1),
            left_styled: cut(&left_line, 1),
            left_kind: SideBySideLineKind::Deletion,
            right_num: Some(1),
            right_styled: cut(&right_line, 2),
            right_kind: SideBySideLineKind::Addition,
        }];
        let expanded = HashSet::from([LineKey::Text(1), LineKey::Text(2)]);
        let rows = split(&base, &expanded, None);
        assert_eq!(rows.len(), 1 + 2);
        match &rows[2] {
            SideBySideRow::Continuation {
                left,
                right,
                right_kind,
                chunk,
                ..
            } => {
                assert_eq!(left.len(), CHUNK_BYTES);
                assert!(right.is_empty());
                assert!(*right_kind == SideBySideLineKind::Empty);
                assert_eq!(*chunk, 1);
            }
            _ => panic!("expected a continuation row"),
        }
    }
}
