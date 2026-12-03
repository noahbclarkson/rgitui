//! The text a copy of selected rows puts on the clipboard.
//!
//! A row draws at most the start of a very long line, but a copy is of the
//! line itself, so a cut-short line is read whole from where it is kept. The
//! rows that show the rest of a line whole add nothing when the line's own
//! row is selected too; selected without it, they copy the pieces they show.

use std::ops::Range;

use rgitui_git::FileDiff;

use crate::expand::full_line_text;
use crate::file_view::FileRow;
use crate::styled::StyledLine;
use crate::{DisplayRow, SideBySideLineKind, SideBySideRow, ThreeWayRow};

/// The whole text of `line`, even where its row draws only the start.
fn whole<'a>(line: &'a StyledLine, diff: Option<&'a FileDiff>) -> &'a str {
    line.clip
        .as_ref()
        .and_then(|clip| full_line_text(diff, &clip.full))
        .unwrap_or(line.text.as_ref())
}

/// Whether the continuation row at `row`, piece `chunk` of its line, adds
/// nothing because the line's own row is in `range`.
fn parent_selected(row: usize, chunk: u32, range: &Range<usize>) -> bool {
    row.checked_sub(chunk as usize + 1)
        .is_some_and(|parent| range.contains(&parent))
}

/// Whether the row after `row` carries on the same line: a line shown whole
/// is one line of text, however many rows it takes.
fn continues(next: Option<u32>, chunk: u32, row: usize, range: &Range<usize>) -> bool {
    range.contains(&(row + 1)) && next == Some(chunk + 1)
}

pub(crate) fn unified(rows: &[DisplayRow], range: Range<usize>, diff: Option<&FileDiff>) -> String {
    let mut text = String::new();
    let chunk_at = |ix: usize| match rows.get(ix) {
        Some(DisplayRow::Continuation { chunk, .. }) => Some(*chunk),
        _ => None,
    };
    for (i, row) in rows.iter().enumerate().take(range.end).skip(range.start) {
        match row {
            DisplayRow::HunkHeader { header, .. } => {
                text.push_str(header);
                text.push('\n');
            }
            DisplayRow::Line { styled, .. } => {
                text.push_str(whole(styled, diff));
                text.push('\n');
            }
            DisplayRow::Continuation {
                text: piece, chunk, ..
            } => {
                if parent_selected(i, *chunk, &range) {
                    continue;
                }
                text.push_str(piece);
                if !continues(chunk_at(i + 1), *chunk, i, &range) {
                    text.push('\n');
                }
            }
        }
    }
    text
}

pub(crate) fn split(
    rows: &[SideBySideRow],
    range: Range<usize>,
    diff: Option<&FileDiff>,
) -> String {
    let mut text = String::new();
    let push_pair = |text: &mut String,
                     left: &str,
                     left_kind: SideBySideLineKind,
                     right: &str,
                     right_kind: SideBySideLineKind| {
        if left_kind != SideBySideLineKind::Empty {
            text.push_str(left);
        }
        if left_kind != SideBySideLineKind::Empty
            && right_kind != SideBySideLineKind::Empty
            && left_kind != SideBySideLineKind::Context
        {
            text.push('\t');
        }
        if right_kind != SideBySideLineKind::Empty && right_kind != SideBySideLineKind::Context {
            text.push_str(right);
        }
        text.push('\n');
    };
    for (i, row) in rows.iter().enumerate().take(range.end).skip(range.start) {
        match row {
            SideBySideRow::HunkHeader { header, .. } => {
                text.push_str(header);
                text.push('\n');
            }
            SideBySideRow::Pair {
                left_styled,
                left_kind,
                right_styled,
                right_kind,
                ..
            } => push_pair(
                &mut text,
                whole(left_styled, diff),
                *left_kind,
                whole(right_styled, diff),
                *right_kind,
            ),
            SideBySideRow::Continuation {
                left,
                left_kind,
                right,
                right_kind,
                chunk,
            } => {
                if !parent_selected(i, *chunk, &range) {
                    push_pair(&mut text, left, *left_kind, right, *right_kind);
                }
            }
        }
    }
    text
}

pub(crate) fn three_way(
    rows: &[ThreeWayRow],
    range: Range<usize>,
    diff: Option<&FileDiff>,
) -> String {
    let mut text = String::new();
    for (i, row) in rows.iter().enumerate().take(range.end).skip(range.start) {
        match row {
            ThreeWayRow::HunkHeader { .. } => {}
            ThreeWayRow::Triple {
                left_styled,
                mid_styled,
                right_styled,
                ..
            } => {
                for line in [left_styled, mid_styled, right_styled] {
                    text.push_str(whole(line, diff));
                    text.push('\n');
                }
            }
            ThreeWayRow::Continuation { texts, chunk, .. } => {
                if !parent_selected(i, *chunk, &range) {
                    for piece in texts {
                        text.push_str(piece);
                        text.push('\n');
                    }
                }
            }
        }
    }
    text
}

/// The whole-file view's rows are one per line, each copied whole.
pub(crate) fn file_rows(rows: &[FileRow], range: Range<usize>) -> String {
    let mut text = String::new();
    for row in rows.iter().take(range.end).skip(range.start) {
        text.push_str(whole(&row.styled, None));
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::styled::{clip, Clipped, FullLine, MAX_LINE_BYTES};
    use crate::DisplayLineKind;
    use rgitui_git::{DiffHunk, DiffLine, FileChangeKind};
    use std::sync::Arc;

    fn long_line() -> String {
        (0..MAX_LINE_BYTES * 2)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect()
    }

    fn diff_with(line: &str) -> FileDiff {
        FileDiff {
            path: "bundle.min.js".into(),
            hunks: vec![DiffHunk {
                old_start: 1,
                old_lines: 0,
                new_start: 1,
                new_lines: 1,
                header: "@@ -0,0 +1 @@".to_string(),
                lines: vec![DiffLine::Addition(format!("{line}\n"))],
            }],
            additions: 1,
            deletions: 0,
            kind: FileChangeKind::Added,
        }
    }

    fn cut_diff_line(line: &str) -> StyledLine {
        let (shown, hidden_bytes) = clip(line);
        StyledLine {
            text: shown.to_string().into(),
            spans: Default::default(),
            clip: Some(Arc::new(Clipped {
                hidden_bytes,
                full: FullLine::Diff { hunk: 0, line: 0 },
            })),
        }
    }

    #[test]
    fn a_cut_short_diff_line_copies_whole() {
        let line = long_line();
        let diff = diff_with(&line);
        let rows = vec![DisplayRow::Line {
            old_num: None,
            new_num: Some(1),
            styled: cut_diff_line(&line),
            kind: DisplayLineKind::Addition,
        }];
        assert_eq!(unified(&rows, 0..1, Some(&diff)), format!("{line}\n"));
    }

    #[test]
    fn pieces_of_a_selected_line_are_not_copied_twice() {
        let line = long_line();
        let diff = diff_with(&line);
        let expanded = crate::expand::unified(
            &[DisplayRow::Line {
                old_num: None,
                new_num: Some(1),
                styled: cut_diff_line(&line),
                kind: DisplayLineKind::Addition,
            }],
            &std::collections::HashSet::from([crate::styled::LineKey::Diff { hunk: 0, line: 0 }]),
            Some(&diff),
        );
        assert!(expanded.len() > 2);
        let all = 0..expanded.len();
        assert_eq!(unified(&expanded, all, Some(&diff)), format!("{line}\n"));
        // The pieces alone copy as the one line they continue.
        let pieces = 1..expanded.len();
        assert_eq!(
            unified(&expanded, pieces, Some(&diff)),
            format!("{}\n", &line[MAX_LINE_BYTES..])
        );
    }

    #[test]
    fn a_cut_short_file_line_copies_whole_without_an_ellipsis() {
        let line = long_line();
        let row = FileRow {
            number: "1".into(),
            styled: StyledLine::plain_clipped(&line, || FullLine::Text {
                id: 0,
                text: line.clone().into(),
            }),
            mark: Default::default(),
        };
        assert_eq!(file_rows(&[row], 0..1), format!("{line}\n"));
    }
}
