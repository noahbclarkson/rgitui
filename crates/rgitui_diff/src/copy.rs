//! The text a copy of selected rows puts on the clipboard.
//!
//! A row draws at most the start of a very long line, but a copy is of the
//! line itself, so a cut-short line is read whole from where it is kept. The
//! rows that show the rest of a line whole add nothing when the line's own
//! row is selected too; selected without it, they copy the pieces they show.
//!
//! The copy variants of the context menu — as a patch, one side only, with
//! line numbers — work from the diff itself: the rows only say which of its
//! lines are picked, by their line numbers.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::ops::Range;

use rgitui_git::{DiffLine, FileChangeKind, FileDiff};

use crate::expand::full_line_text;
use crate::file_view::FileRow;
use crate::styled::StyledLine;
use crate::{DisplayRow, SideBySideLineKind, SideBySideRow, ThreeWayRow};

/// The whole text of `line`, even where its row draws only the start.
pub(crate) fn whole<'a>(line: &'a StyledLine, diff: Option<&'a FileDiff>) -> &'a str {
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
            // A note about the line above, not a line of the file.
            DisplayRow::NoNewline { .. } => {}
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
            SideBySideRow::NoNewline { .. } => {}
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

/// The whole-file view's rows with their line numbers.
pub(crate) fn file_rows_numbered(rows: &[FileRow], range: Range<usize>) -> String {
    let rows: Vec<&FileRow> = rows.iter().take(range.end).skip(range.start).collect();
    let width = rows.last().map_or(1, |row| row.number.len());
    let mut text = String::new();
    for row in rows {
        let _ = writeln!(
            text,
            "{:>width$} {}",
            row.number,
            whole(&row.styled, None),
            width = width
        );
    }
    text
}

/// The diff's lines a copy takes, by their numbers: an unchanged line counts
/// on both sides, a deleted one on the old side, an added one on the new.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct PickedLines {
    pub old: HashSet<usize>,
    pub new: HashSet<usize>,
}

impl PickedLines {
    pub fn is_empty(&self) -> bool {
        self.old.is_empty() && self.new.is_empty()
    }

    fn pick(&mut self, old: Option<usize>, new: Option<usize>) {
        self.old.extend(old);
        self.new.extend(new);
    }
}

/// Which side of a side-by-side row a selection is confined to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Old,
    New,
}

/// The lines unified rows `range` show.
pub(crate) fn picked_unified(rows: &[DisplayRow], range: Range<usize>) -> PickedLines {
    let mut picked = PickedLines::default();
    for row in rows.iter().take(range.end).skip(range.start) {
        if let DisplayRow::Line {
            old_num, new_num, ..
        } = row
        {
            picked.pick(*old_num, *new_num);
        }
    }
    picked
}

/// The lines side-by-side rows `range` show, on `side` alone when given.
pub(crate) fn picked_split(
    rows: &[SideBySideRow],
    range: Range<usize>,
    side: Option<Side>,
) -> PickedLines {
    let mut picked = PickedLines::default();
    for row in rows.iter().take(range.end).skip(range.start) {
        let SideBySideRow::Pair {
            left_num,
            left_kind,
            right_num,
            right_kind,
            ..
        } = row
        else {
            continue;
        };
        if *left_kind == SideBySideLineKind::Context {
            picked.pick(*left_num, *right_num);
            continue;
        }
        if side != Some(Side::New) && *left_kind == SideBySideLineKind::Deletion {
            picked.pick(*left_num, None);
        }
        if side != Some(Side::Old) && *right_kind == SideBySideLineKind::Addition {
            picked.pick(None, *right_num);
        }
    }
    picked
}

/// One line of the diff a copy takes.
struct Picked<'a> {
    line: &'a DiffLine,
    old: Option<usize>,
    new: Option<usize>,
}

/// The lines of `diff` in `picked`, hunk by hunk, in file order. Each hunk's
/// entry is every line of the hunk with whether it was picked.
fn walk<'a>(diff: &'a FileDiff, picked: &PickedLines) -> Vec<Vec<(Picked<'a>, bool)>> {
    diff.hunks
        .iter()
        .map(|hunk| {
            let mut old = hunk.old_start as usize;
            let mut new = hunk.new_start as usize;
            hunk.lines
                .iter()
                .map(|line| {
                    let (old_num, new_num) = match line {
                        DiffLine::Context(_) => (Some(old), Some(new)),
                        DiffLine::Deletion(_) => (Some(old), None),
                        DiffLine::Addition(_) => (None, Some(new)),
                        DiffLine::NoNewline => (None, None),
                    };
                    old += usize::from(old_num.is_some());
                    new += usize::from(new_num.is_some());
                    let is_picked = match line {
                        DiffLine::Context(_) => {
                            old_num.is_some_and(|n| picked.old.contains(&n))
                                || new_num.is_some_and(|n| picked.new.contains(&n))
                        }
                        DiffLine::Deletion(_) => old_num.is_some_and(|n| picked.old.contains(&n)),
                        DiffLine::Addition(_) => new_num.is_some_and(|n| picked.new.contains(&n)),
                        DiffLine::NoNewline => false,
                    };
                    (
                        Picked {
                            line,
                            old: old_num,
                            new: new_num,
                        },
                        is_picked,
                    )
                })
                .collect()
        })
        .collect()
}

/// The picked lines as they read in one version of the file: unchanged and
/// added lines for the new side, unchanged and deleted ones for the old.
pub(crate) fn one_side(diff: &FileDiff, picked: &PickedLines, side: Side) -> String {
    let mut text = String::new();
    for hunk in walk(diff, picked) {
        for (line, is_picked) in hunk {
            let on_side = matches!(
                (line.line, side),
                (DiffLine::Context(_), _)
                    | (DiffLine::Addition(_), Side::New)
                    | (DiffLine::Deletion(_), Side::Old)
            );
            if is_picked && on_side {
                text.push_str(line.line.content());
                text.push('\n');
            }
        }
    }
    text
}

/// The picked lines with their old and new line numbers and their sign.
pub(crate) fn numbered(diff: &FileDiff, picked: &PickedLines) -> String {
    let hunks = walk(diff, picked);
    let width = hunks
        .iter()
        .flatten()
        .filter(|(_, is_picked)| *is_picked)
        .flat_map(|(line, _)| [line.old, line.new])
        .flatten()
        .max()
        .map_or(1, |largest| largest.to_string().len());
    let number = |n: Option<usize>| n.map(|n| n.to_string()).unwrap_or_default();
    let mut text = String::new();
    for (line, is_picked) in hunks.iter().flatten() {
        if !is_picked {
            continue;
        }
        let sign = match line.line {
            DiffLine::Addition(_) => '+',
            DiffLine::Deletion(_) => '-',
            DiffLine::Context(_) | DiffLine::NoNewline => ' ',
        };
        let _ = writeln!(
            text,
            "{:>width$} {:>width$} {sign}{}",
            number(line.old),
            number(line.new),
            line.line.content(),
            width = width
        );
    }
    text
}

/// The picked changes as a patch `git apply` takes: a file header, then for
/// every hunk with a picked change a hunk header and its lines. An unpicked
/// deletion stays as an unchanged line and an unpicked addition is left out,
/// as `git add -p` builds a partial hunk, and each hunk's new start accounts
/// for the hunks before it.
pub(crate) fn patch(diff: &FileDiff, picked: &PickedLines) -> String {
    let new_path = diff.path.to_string_lossy().replace('\\', "/");
    let old_path = diff.old_path.as_ref().map_or_else(
        || new_path.clone(),
        |path| path.to_string_lossy().replace('\\', "/"),
    );
    let mut text = format!("diff --git a/{old_path} b/{new_path}\n");
    let (from, to) = match diff.kind {
        FileChangeKind::Added | FileChangeKind::Untracked => {
            ("/dev/null".to_string(), format!("b/{new_path}"))
        }
        FileChangeKind::Deleted => (format!("a/{old_path}"), "/dev/null".to_string()),
        _ => (format!("a/{old_path}"), format!("b/{new_path}")),
    };
    let _ = writeln!(text, "--- {from}\n+++ {to}");

    let mut offset: i64 = 0;
    let mut any = false;
    for (hunk, lines) in diff.hunks.iter().zip(walk(diff, picked)) {
        if !lines.iter().any(|(line, is_picked)| {
            *is_picked && matches!(line.line, DiffLine::Addition(_) | DiffLine::Deletion(_))
        }) {
            continue;
        }
        let mut body = String::new();
        let (mut old_count, mut new_count) = (0i64, 0i64);
        let mut previous_emitted = false;
        for (line, is_picked) in &lines {
            let sign = match (line.line, is_picked) {
                (DiffLine::Context(_), _) | (DiffLine::Deletion(_), false) => Some(' '),
                (DiffLine::Deletion(_), true) => Some('-'),
                (DiffLine::Addition(_), true) => Some('+'),
                (DiffLine::Addition(_), false) => None,
                (DiffLine::NoNewline, _) => {
                    if previous_emitted {
                        body.push_str("\\ No newline at end of file\n");
                    }
                    continue;
                }
            };
            previous_emitted = sign.is_some();
            let Some(sign) = sign else {
                continue;
            };
            old_count += i64::from(sign != '+');
            new_count += i64::from(sign != '-');
            body.push(sign);
            body.push_str(line.line.raw().unwrap_or_default());
            if !body.ends_with('\n') {
                body.push('\n');
            }
        }
        let old_start = i64::from(hunk.old_start);
        // A side with no lines is numbered by the line before it.
        let new_start = if old_count == 0 {
            old_start + 1 + offset
        } else if new_count == 0 {
            old_start - 1 + offset
        } else {
            old_start + offset
        }
        .max(0);
        let _ = writeln!(
            text,
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
        );
        text.push_str(&body);
        offset += new_count - old_count;
        any = true;
    }
    if any {
        text
    } else {
        String::new()
    }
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
            old_path: None,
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
            against_first_parent: false,
        }
    }

    fn cut_diff_line(line: &str) -> StyledLine {
        let (shown, hidden_bytes) = clip(line);
        StyledLine {
            text: shown.to_string().into(),
            shown: None,
            spans: Default::default(),
            clip: Some(Arc::new(Clipped {
                hidden_bytes,
                full: FullLine::Diff { hunk: 0, line: 0 },
            })),
            eol: None,
        }
    }

    /// Two hunks of a file: a substitution of lines 2-3 by one line, and an
    /// insertion after line 10, the last line of the new version having no
    /// newline.
    fn two_hunks() -> FileDiff {
        FileDiff {
            path: "src/lib.rs".into(),
            old_path: None,
            hunks: vec![
                DiffHunk {
                    old_start: 1,
                    old_lines: 4,
                    new_start: 1,
                    new_lines: 3,
                    header: "@@ -1,4 +1,3 @@".to_string(),
                    lines: vec![
                        DiffLine::Context("one\n".to_string()),
                        DiffLine::Deletion("two\n".to_string()),
                        DiffLine::Deletion("three\n".to_string()),
                        DiffLine::Addition("TWO\n".to_string()),
                        DiffLine::Context("four\n".to_string()),
                    ],
                },
                DiffHunk {
                    old_start: 10,
                    old_lines: 1,
                    new_start: 9,
                    new_lines: 2,
                    header: "@@ -10 +9,2 @@".to_string(),
                    lines: vec![
                        DiffLine::Context("ten\n".to_string()),
                        DiffLine::Addition("eleven".to_string()),
                        DiffLine::NoNewline,
                    ],
                },
            ],
            additions: 2,
            deletions: 2,
            kind: FileChangeKind::Modified,
            against_first_parent: false,
        }
    }

    fn all_of(diff: &FileDiff) -> PickedLines {
        let mut picked = PickedLines::default();
        for hunk in walk(diff, &PickedLines::default()) {
            for (line, _) in hunk {
                picked.pick(line.old, line.new);
            }
        }
        picked
    }

    #[test]
    fn a_whole_file_patch_reproduces_the_hunks() {
        let diff = two_hunks();
        assert_eq!(
            patch(&diff, &all_of(&diff)),
            "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n\
             @@ -1,4 +1,3 @@\n one\n-two\n-three\n+TWO\n four\n\
             @@ -10,1 +9,2 @@\n ten\n+eleven\n\\ No newline at end of file\n"
        );
    }

    #[test]
    fn a_partial_patch_keeps_unpicked_deletions_as_context_and_drops_unpicked_additions() {
        let diff = two_hunks();
        // Only "three" is picked: "two" stays, "TWO" is not added.
        let picked = PickedLines {
            old: HashSet::from([3]),
            new: HashSet::new(),
        };
        assert_eq!(
            patch(&diff, &picked),
            "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n\
             @@ -1,4 +1,3 @@\n one\n two\n-three\n four\n"
        );
        // A later hunk starts where the earlier hunks left the new side.
        let picked = PickedLines {
            old: HashSet::new(),
            new: HashSet::from([10]),
        };
        assert!(patch(&diff, &picked).contains("@@ -10,1 +10,2 @@\n ten\n+eleven\n"));
    }

    #[test]
    fn nothing_picked_is_no_patch() {
        let diff = two_hunks();
        let only_context = PickedLines {
            old: HashSet::from([1]),
            new: HashSet::from([1]),
        };
        assert_eq!(patch(&diff, &only_context), "");
    }

    #[test]
    fn one_side_reads_as_that_version() {
        let diff = two_hunks();
        let all = all_of(&diff);
        assert_eq!(
            one_side(&diff, &all, Side::New),
            "one\nTWO\nfour\nten\neleven\n"
        );
        assert_eq!(
            one_side(&diff, &all, Side::Old),
            "one\ntwo\nthree\nfour\nten\n"
        );
    }

    #[test]
    fn numbered_lines_carry_both_numbers_and_the_sign() {
        let diff = two_hunks();
        let picked = PickedLines {
            old: HashSet::from([1, 2]),
            new: HashSet::from([1, 2]),
        };
        assert_eq!(numbered(&diff, &picked), "1 1  one\n2   -two\n  2 +TWO\n");
    }

    #[test]
    fn a_split_selection_on_one_side_picks_only_that_sides_changes() {
        let rows = vec![SideBySideRow::Pair {
            left_num: Some(2),
            left_styled: StyledLine::plain("two"),
            left_kind: SideBySideLineKind::Deletion,
            right_num: Some(2),
            right_styled: StyledLine::plain("TWO"),
            right_kind: SideBySideLineKind::Addition,
        }];
        let left = picked_split(&rows, 0..1, Some(Side::Old));
        assert_eq!(left.old, HashSet::from([2]));
        assert!(left.new.is_empty());
        let both = picked_split(&rows, 0..1, None);
        assert_eq!(both.new, HashSet::from([2]));
        assert!(!both.is_empty());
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
