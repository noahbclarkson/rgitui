//! The editing model behind [`super::TextInput`], free of gpui.
//!
//! Text, the selection, the composing (IME) range and the undo history live
//! here, together with every rule about where the caret may stand and where a
//! movement takes it. All offsets are UTF-8 byte offsets into the text and are
//! kept on grapheme cluster boundaries, so an emoji with a skin-tone modifier,
//! a flag or a letter with a combining accent is one step for the caret, one
//! Backspace and one unit of selection, as in a native field. The platform's
//! text services count in UTF-16; the conversions are here too.
//!
//! Layout-dependent movement (Up/Down across wrapped rows, clicks) belongs to
//! the view, which turns positions into offsets and hands them to
//! [`EditBuffer::move_to`].

use std::borrow::Cow;
use std::ops::Range;

use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

/// How many undo steps a field keeps. A commit message rarely needs more, and
/// the history is dropped when the field is reset by its owner.
const MAX_UNDO_STEPS: usize = 200;

/// Upper bound on the text the undo history may hold in total. Each step keeps
/// a copy of the text, so a few pastes of a large log must not grow memory
/// without limit; the oldest steps go first.
const MAX_UNDO_BYTES: usize = 8 * 1024 * 1024;

/// What an edit was, which decides whether it joins the previous undo step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    /// Characters typed one after another. A run of typing is undone a word
    /// at a time: the step ends where a new word starts after whitespace.
    Typing,
    /// Backspace pressed repeatedly at the caret.
    DeleteBackward,
    /// Delete pressed repeatedly at the caret.
    DeleteForward,
    /// An IME composition, from its first marked text to its commit.
    Composition,
    /// Anything else (paste, cut, a word deletion, a replacement by the app):
    /// always its own step.
    Other,
}

/// The character classes word movement steps over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Whitespace,
    Punctuation,
    Word,
}

fn class_of(grapheme: &str) -> CharClass {
    let Some(first) = grapheme.chars().next() else {
        return CharClass::Whitespace;
    };
    if first.is_whitespace() {
        CharClass::Whitespace
    } else if first.is_alphanumeric() || first == '_' {
        CharClass::Word
    } else {
        CharClass::Punctuation
    }
}

/// The grapheme boundary at or before `offset`.
pub fn floor_grapheme(text: &str, offset: usize) -> usize {
    let offset = floor_char(text, offset);
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    match cursor.is_boundary(text, 0) {
        Ok(true) => offset,
        _ => prev_grapheme(text, offset),
    }
}

/// The grapheme boundary before `offset`, or 0.
pub fn prev_grapheme(text: &str, offset: usize) -> usize {
    let offset = floor_char(text, offset);
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    cursor.prev_boundary(text, 0).ok().flatten().unwrap_or(0)
}

/// The grapheme boundary after `offset`, or the end of the text.
pub fn next_grapheme(text: &str, offset: usize) -> usize {
    let offset = floor_char(text, offset);
    let mut cursor = GraphemeCursor::new(offset, text.len(), true);
    cursor
        .next_boundary(text, 0)
        .ok()
        .flatten()
        .unwrap_or(text.len())
}

/// `offset` moved back onto a char boundary and into the text.
fn floor_char(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Start of the word before `offset`: whitespace is skipped, then a run of
/// one class (letters and digits, or punctuation). Ctrl+Left on Windows and
/// Linux, Option+Left on macOS.
pub fn prev_word_start(text: &str, offset: usize) -> usize {
    let offset = floor_grapheme(text, offset);
    let mut graphemes = text[..offset].grapheme_indices(true).rev().peekable();
    while graphemes
        .peek()
        .is_some_and(|(_, g)| class_of(g) == CharClass::Whitespace)
    {
        graphemes.next();
    }
    let Some(&(mut start, first)) = graphemes.peek() else {
        return 0;
    };
    let class = class_of(first);
    for (index, grapheme) in graphemes {
        if class_of(grapheme) != class {
            break;
        }
        start = index;
    }
    start
}

/// End of the word after `offset`: whitespace is skipped, then a run of one
/// class. Option+Right on macOS.
pub fn next_word_end(text: &str, offset: usize) -> usize {
    let offset = floor_grapheme(text, offset);
    let mut graphemes = text[offset..].grapheme_indices(true).peekable();
    while graphemes
        .peek()
        .is_some_and(|(_, g)| class_of(g) == CharClass::Whitespace)
    {
        graphemes.next();
    }
    let Some(&(_, first)) = graphemes.peek() else {
        return text.len();
    };
    let class = class_of(first);
    for (index, grapheme) in graphemes {
        if class_of(grapheme) != class {
            return offset + index;
        }
    }
    text.len()
}

/// Start of the next word after `offset`: the rest of the current run, then
/// the whitespace after it. Ctrl+Right on Windows and Linux, as in native
/// edit controls.
pub fn next_word_start(text: &str, offset: usize) -> usize {
    let offset = floor_grapheme(text, offset);
    let mut graphemes = text[offset..].grapheme_indices(true).peekable();
    if let Some(&(_, first)) = graphemes.peek() {
        let class = class_of(first);
        if class != CharClass::Whitespace {
            while graphemes.peek().is_some_and(|(_, g)| class_of(g) == class) {
                graphemes.next();
            }
        }
    }
    while graphemes
        .peek()
        .is_some_and(|(_, g)| class_of(g) == CharClass::Whitespace)
    {
        graphemes.next();
    }
    graphemes
        .peek()
        .map_or(text.len(), |(index, _)| offset + index)
}

/// The run of one class around `offset`, for a double-click. At the end of the
/// text, or of a line, the run before the offset.
pub fn word_range_at(text: &str, offset: usize) -> Range<usize> {
    let offset = floor_grapheme(text, offset);
    let after = text[offset..].graphemes(true).next();
    let before = text[..offset].graphemes(true).next_back();
    let class = match (after, before) {
        (Some(after), _) if after != "\n" => class_of(after),
        (_, Some(before)) if before != "\n" => {
            let start = prev_grapheme(text, offset);
            return word_range_at(text, start);
        }
        _ => return offset..offset,
    };

    let mut start = offset;
    for (index, grapheme) in text[..offset].grapheme_indices(true).rev() {
        if grapheme == "\n" || class_of(grapheme) != class {
            break;
        }
        start = index;
    }
    let mut end = text.len();
    for (index, grapheme) in text[offset..].grapheme_indices(true) {
        if grapheme == "\n" || class_of(grapheme) != class {
            end = offset + index;
            break;
        }
    }
    start..end
}

/// Start of the logical line (paragraph) containing `offset`.
pub fn line_start(text: &str, offset: usize) -> usize {
    let offset = offset.min(text.len());
    text[..offset].rfind('\n').map_or(0, |newline| newline + 1)
}

/// End of the logical line containing `offset`, before its newline.
pub fn line_end(text: &str, offset: usize) -> usize {
    let offset = offset.min(text.len());
    text[offset..]
        .find('\n')
        .map_or(text.len(), |newline| offset + newline)
}

/// The logical line around `offset`, without its newline, for a triple-click.
pub fn line_range_at(text: &str, offset: usize) -> Range<usize> {
    line_start(text, offset)..line_end(text, offset)
}

/// The UTF-16 length of `text[..offset]`.
pub fn offset_to_utf16(text: &str, offset: usize) -> usize {
    text[..floor_char(text, offset)].encode_utf16().count()
}

/// The byte offset of the UTF-16 offset `utf16`, clamped to the text and to
/// a char boundary (a platform may name the middle of a surrogate pair).
pub fn offset_from_utf16(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units >= utf16 {
            return index;
        }
        units += ch.len_utf16();
        if units > utf16 {
            return index;
        }
    }
    text.len()
}

pub fn range_to_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    offset_to_utf16(text, range.start)..offset_to_utf16(text, range.end)
}

pub fn range_from_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    let start = offset_from_utf16(text, range.start);
    let end = offset_from_utf16(text, range.end).max(start);
    start..end
}

/// Text as it may be inserted into a field.
///
/// Line endings become `\n`. A single-line field cannot hold a line break, so
/// leading and trailing breaks are dropped (a copied branch name usually ends
/// in one) and each run of breaks between lines becomes one space, which keeps
/// the words of a pasted paragraph apart. Other control characters are
/// removed in both kinds of field; a tab survives only in a multi-line one.
pub fn sanitize(text: &str, multiline: bool) -> Cow<'_, str> {
    let clean = |c: char| !c.is_control() || c == '\n' || (multiline && c == '\t');
    if text.chars().all(clean) && !text.contains('\r') && (multiline || !text.contains('\n')) {
        return Cow::Borrowed(text);
    }

    let normalised = text.replace("\r\n", "\n").replace('\r', "\n");
    let filtered: String = normalised
        .chars()
        .map(|c| if c == '\t' && !multiline { ' ' } else { c })
        .filter(|&c| clean(c))
        .collect();
    if multiline {
        return Cow::Owned(filtered);
    }

    let mut flat = String::with_capacity(filtered.len());
    for (index, line) in filtered
        .trim_matches('\n')
        .split('\n')
        .filter(|line| !line.is_empty())
        .enumerate()
    {
        if index > 0 && !flat.ends_with(' ') && !line.starts_with(' ') {
            flat.push(' ');
        }
        flat.push_str(line);
    }
    Cow::Owned(flat)
}

/// The text and selection at one point in time, as the undo history keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    text: String,
    anchor: usize,
    head: usize,
}

/// The edit the next one may merge into.
#[derive(Debug, Clone, Copy)]
struct OpenStep {
    kind: EditKind,
    /// Where the next edit of the same kind must happen to join this step.
    caret: usize,
    /// Whether the last character typed was whitespace, so the next word
    /// starts a new step.
    after_whitespace: bool,
}

#[derive(Debug, Default)]
struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    open: Option<OpenStep>,
}

impl History {
    fn joins(&self, kind: EditKind, range: &Range<usize>, inserted: &str) -> bool {
        let Some(open) = self.open else {
            return false;
        };
        if open.kind != kind {
            return false;
        }
        match kind {
            EditKind::Typing => {
                let starts_word = inserted.chars().next().is_some_and(|c| !c.is_whitespace());
                range.is_empty()
                    && range.start == open.caret
                    && !(open.after_whitespace && starts_word)
                    && !inserted.contains('\n')
            }
            EditKind::DeleteBackward => range.end == open.caret && inserted.is_empty(),
            EditKind::DeleteForward => range.start == open.caret && inserted.is_empty(),
            EditKind::Composition => true,
            EditKind::Other => false,
        }
    }

    fn push(&mut self, snapshot: Snapshot) {
        self.undo.push(snapshot);
        self.redo.clear();
        if self.undo.len() > MAX_UNDO_STEPS {
            self.undo.remove(0);
        }
        let mut bytes: usize = self.undo.iter().map(|s| s.text.len()).sum();
        while bytes > MAX_UNDO_BYTES && self.undo.len() > 1 {
            bytes -= self.undo.remove(0).text.len();
        }
    }
}

/// A field's text, selection, composing range and undo history.
#[derive(Debug, Default)]
pub struct EditBuffer {
    text: String,
    /// Where the selection started; it stays put while the head moves.
    anchor: usize,
    /// The caret: the end of the selection that moves.
    head: usize,
    /// Text the IME is still composing, shown underlined, replaced as the user
    /// composes and committed by the IME.
    marked: Option<Range<usize>>,
    multiline: bool,
    history: History,
}

impl EditBuffer {
    pub fn new(multiline: bool) -> Self {
        Self {
            multiline,
            ..Self::default()
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_multiline(&self) -> bool {
        self.multiline
    }

    pub fn set_multiline(&mut self, multiline: bool) {
        self.multiline = multiline;
    }

    /// The caret.
    pub fn head(&self) -> usize {
        self.head
    }

    pub fn anchor(&self) -> usize {
        self.anchor
    }

    /// The selection as an ordered range; empty when nothing is selected.
    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// Whether the caret sits at the start of the selection.
    pub fn is_reversed(&self) -> bool {
        self.head < self.anchor
    }

    pub fn has_selection(&self) -> bool {
        self.anchor != self.head
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }

    pub fn marked_range(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub fn can_undo(&self) -> bool {
        !self.history.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.history.redo.is_empty()
    }

    /// Replaces the text from outside, as a fresh document: the caret goes to
    /// the end and the history is forgotten. For a field the app fills or
    /// resets, where undoing back past the reset would be a surprise.
    pub fn reset(&mut self, text: &str) {
        self.text = sanitize(text, self.multiline).into_owned();
        self.anchor = self.text.len();
        self.head = self.text.len();
        self.marked = None;
        self.history = History::default();
    }

    /// Replaces the whole text as one undoable step, with the caret at the
    /// end. For text the app writes on the user's behalf, such as a generated
    /// commit message, which the user must be able to take back.
    pub fn replace_all(&mut self, text: &str) -> bool {
        let range = 0..self.text.len();
        self.marked = None;
        self.replace(range, text, EditKind::Other)
    }

    /// Moves the caret to `offset`, extending the selection from its anchor
    /// when `extend` is set and collapsing it otherwise.
    pub fn move_to(&mut self, offset: usize, extend: bool) {
        let offset = floor_grapheme(&self.text, offset);
        self.head = offset;
        if !extend {
            self.anchor = offset;
        }
        self.history.open = None;
    }

    /// Selects `range`, with the caret at its end (or its start if `reversed`).
    pub fn select(&mut self, range: Range<usize>, reversed: bool) {
        let start = floor_grapheme(&self.text, range.start);
        let end = floor_grapheme(&self.text, range.end).max(start);
        (self.anchor, self.head) = if reversed { (end, start) } else { (start, end) };
        self.history.open = None;
    }

    pub fn select_all(&mut self) {
        self.select(0..self.text.len(), false);
    }

    /// Left: collapses a selection to its start, otherwise one grapheme back.
    pub fn move_left(&mut self) {
        let target = if self.has_selection() {
            self.selection().start
        } else {
            prev_grapheme(&self.text, self.head)
        };
        self.move_to(target, false);
    }

    /// Right: collapses a selection to its end, otherwise one grapheme on.
    pub fn move_right(&mut self) {
        let target = if self.has_selection() {
            self.selection().end
        } else {
            next_grapheme(&self.text, self.head)
        };
        self.move_to(target, false);
    }

    /// Replaces `range` with `new_text` and puts the caret after it. Returns
    /// whether the text changed.
    pub fn replace(&mut self, range: Range<usize>, new_text: &str, kind: EditKind) -> bool {
        let new_text = sanitize(new_text, self.multiline);
        let start = floor_char(&self.text, range.start);
        let end = floor_char(&self.text, range.end).max(start);
        let range = start..end;
        if range.is_empty() && new_text.is_empty() {
            return false;
        }
        if self.text[range.clone()] == *new_text {
            self.marked = None;
            self.move_to(range.start + new_text.len(), false);
            return false;
        }

        if !self.history.joins(kind, &range, &new_text) {
            self.history.push(self.snapshot());
        }
        self.text.replace_range(range.clone(), &new_text);
        let caret = range.start + new_text.len();
        self.anchor = caret;
        self.head = caret;
        self.marked = None;
        self.history.open = (kind != EditKind::Other).then(|| OpenStep {
            kind,
            caret,
            after_whitespace: new_text
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace),
        });
        true
    }

    /// Types `text` over the composing range, else the selection.
    pub fn insert(&mut self, text: &str, kind: EditKind) -> bool {
        let range = self.marked.clone().unwrap_or_else(|| self.selection());
        self.replace(range, text, kind)
    }

    /// Backspace: the selection, else the grapheme before the caret.
    pub fn backspace(&mut self) -> bool {
        if self.has_selection() {
            return self.replace(self.selection(), "", EditKind::Other);
        }
        let start = prev_grapheme(&self.text, self.head);
        self.replace(start..self.head, "", EditKind::DeleteBackward)
    }

    /// Delete: the selection, else the grapheme after the caret.
    pub fn delete(&mut self) -> bool {
        if self.has_selection() {
            return self.replace(self.selection(), "", EditKind::Other);
        }
        let end = next_grapheme(&self.text, self.head);
        self.replace(self.head..end, "", EditKind::DeleteForward)
    }

    /// Deletes the selection, else from the caret back to `target` (or on to
    /// it), as one step.
    pub fn delete_to(&mut self, target: usize) -> bool {
        let range = if self.has_selection() {
            self.selection()
        } else {
            self.head.min(target)..self.head.max(target)
        };
        self.replace(range, "", EditKind::Other)
    }

    /// Replaces the composing range (else the selection) with `text` and marks
    /// it as still composing. `selected` is the caret or selection the IME
    /// wants inside the new text, relative to its start, in bytes.
    pub fn compose(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection());
        let start = range.start;
        // Marked text is replaced verbatim: sanitising it would desynchronise
        // the offsets the IME computed against what it sent.
        let changed = self.text[range.clone()] != *text;
        if changed && !self.history.joins(EditKind::Composition, &range, text) {
            self.history.push(self.snapshot());
        }
        self.text.replace_range(range, text);
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        let (anchor, head) = match selected {
            Some(selected) => (
                start + selected.start.min(text.len()),
                start + selected.end.min(text.len()),
            ),
            None => (start + text.len(), start + text.len()),
        };
        self.anchor = floor_char(&self.text, anchor);
        self.head = floor_char(&self.text, head);
        self.history.open = Some(OpenStep {
            kind: EditKind::Composition,
            caret: self.head,
            after_whitespace: false,
        });
    }

    /// Ends a composition, keeping the composed text as typed.
    pub fn unmark(&mut self) {
        if self.marked.take().is_some() {
            self.history.open = None;
        }
    }

    /// Puts back the state before the last step.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.history.undo.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.history.redo.push(current);
        self.restore(previous);
        true
    }

    /// Reapplies the last undone step.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.history.redo.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.history.undo.push(current);
        self.restore(next);
        true
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            anchor: self.anchor,
            head: self.head,
        }
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.text = snapshot.text;
        self.anchor = snapshot.anchor.min(self.text.len());
        self.head = snapshot.head.min(self.text.len());
        self.marked = None;
        self.history.open = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(text: &str) -> EditBuffer {
        let mut buffer = EditBuffer::new(false);
        buffer.reset(text);
        buffer
    }

    fn type_str(buffer: &mut EditBuffer, text: &str) {
        for grapheme in text.graphemes(true) {
            buffer.insert(grapheme, EditKind::Typing);
        }
    }

    #[test]
    fn the_caret_steps_over_whole_graphemes() {
        // e + combining acute, a family emoji joined with ZWJs, a flag.
        let text = "e\u{301}👨‍👩‍👧🇳🇿x";
        let mut offsets = vec![0];
        let mut offset = 0;
        while offset < text.len() {
            offset = next_grapheme(text, offset);
            offsets.push(offset);
        }
        assert_eq!(offsets.len(), 5, "{offsets:?}");
        assert_eq!(&text[offsets[0]..offsets[1]], "e\u{301}");
        assert_eq!(&text[offsets[3]..offsets[4]], "x");

        let mut back = vec![text.len()];
        let mut offset = text.len();
        while offset > 0 {
            offset = prev_grapheme(text, offset);
            back.push(offset);
        }
        back.reverse();
        assert_eq!(back, offsets);
    }

    #[test]
    fn an_offset_inside_a_grapheme_snaps_back_to_its_start() {
        let text = "ae\u{301}b";
        assert_eq!(floor_grapheme(text, 2), 1);
        assert_eq!(floor_grapheme(text, 3), 1);
        assert_eq!(floor_grapheme(text, 4), 4);
        assert_eq!(floor_grapheme(text, 99), text.len());
    }

    #[test]
    fn backspace_removes_one_grapheme_not_one_byte() {
        let mut b = buffer("ok👍🏽");
        assert!(b.backspace());
        assert_eq!(b.text(), "ok");
        let mut b = buffer("漢字");
        b.backspace();
        assert_eq!(b.text(), "漢");
    }

    #[test]
    fn delete_removes_the_grapheme_after_the_caret() {
        let mut b = buffer("e\u{301}x");
        b.move_to(0, false);
        b.delete();
        assert_eq!(b.text(), "x");
        b.move_to(1, false);
        assert!(!b.delete(), "nothing after the caret");
    }

    #[test]
    fn word_movement_skips_whitespace_then_one_class() {
        let text = "fix(ui): caret  position";
        assert_eq!(prev_word_start(text, text.len()), 16);
        assert_eq!(prev_word_start(text, 16), 9);
        assert_eq!(prev_word_start(text, 9), 6, "the `):` run is one step");
        assert_eq!(prev_word_start(text, 6), 4);
        assert_eq!(prev_word_start(text, 4), 3);
        assert_eq!(prev_word_start(text, 3), 0);
        assert_eq!(prev_word_start(text, 0), 0);

        assert_eq!(next_word_end(text, 0), 3);
        assert_eq!(next_word_end(text, 3), 4);
        assert_eq!(next_word_end(text, 8), 14);
        assert_eq!(next_word_end(text, 14), text.len());

        assert_eq!(next_word_start(text, 0), 3);
        assert_eq!(
            next_word_start(text, 9),
            16,
            "past the word and both spaces"
        );
        assert_eq!(next_word_start(text, 16), text.len());
    }

    #[test]
    fn word_movement_treats_non_latin_letters_as_word_characters() {
        let text = "naïve café 漢字";
        assert_eq!(next_word_end(text, 0), "naïve".len());
        assert_eq!(prev_word_start(text, text.len()), "naïve café ".len());
    }

    #[test]
    fn double_click_selects_the_run_under_the_pointer() {
        let text = "feat/polish-pass now";
        assert_eq!(word_range_at(text, 1), 0..4);
        assert_eq!(word_range_at(text, 4), 4..5);
        assert_eq!(word_range_at(text, 7), 5..11);
        assert_eq!(word_range_at(text, text.len()), 17..20);
        let lines = "one\n\ntwo";
        assert_eq!(
            word_range_at(lines, 4),
            4..4,
            "an empty line selects nothing"
        );
        assert_eq!(
            word_range_at(lines, 3),
            0..3,
            "end of a line takes the word before"
        );
    }

    #[test]
    fn triple_click_selects_the_logical_line_without_its_break() {
        let text = "summary\n\nbody line\nlast";
        assert_eq!(line_range_at(text, 12), 9..18);
        assert_eq!(line_range_at(text, 8), 8..8);
        assert_eq!(line_range_at(text, text.len()), 19..23);
    }

    #[test]
    fn utf16_offsets_round_trip_through_surrogate_pairs() {
        let text = "a🙂漢é";
        assert_eq!(offset_to_utf16(text, 0), 0);
        assert_eq!(offset_to_utf16(text, 1), 1);
        assert_eq!(offset_to_utf16(text, 5), 3);
        assert_eq!(offset_to_utf16(text, 8), 4);
        assert_eq!(offset_to_utf16(text, text.len()), 5);
        for offset in [0, 1, 5, 8, text.len()] {
            assert_eq!(
                offset_from_utf16(text, offset_to_utf16(text, offset)),
                offset
            );
        }
        assert_eq!(offset_from_utf16(text, 2), 1, "middle of a surrogate pair");
        assert_eq!(offset_from_utf16(text, 99), text.len());
        let reversed = Range { start: 3, end: 1 };
        assert_eq!(
            range_from_utf16(text, &reversed),
            5..5,
            "a reversed range collapses"
        );
    }

    #[test]
    fn a_paste_into_a_single_line_field_is_flattened() {
        assert_eq!(sanitize("feature/x\n", false), "feature/x");
        assert_eq!(sanitize("\r\nfeature/x\r\n", false), "feature/x");
        assert_eq!(sanitize("first line\nsecond", false), "first line second");
        assert_eq!(sanitize("a\n\n\nb", false), "a b");
        assert_eq!(sanitize("a \nb", false), "a b", "no doubled space");
        assert_eq!(sanitize("tab\there", false), "tab here");
        assert_eq!(sanitize("bell\u{7}", false), "bell");
        assert!(matches!(sanitize("plain", false), Cow::Borrowed(_)));
    }

    #[test]
    fn a_paste_into_a_multi_line_field_keeps_its_lines() {
        assert_eq!(sanitize("a\r\nb\rc", true), "a\nb\nc");
        assert_eq!(sanitize("\tindented\n", true), "\tindented\n");
        assert_eq!(sanitize("esc\u{1b}", true), "esc");
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut b = buffer("hello world");
        b.select(0..5, false);
        type_str(&mut b, "bye");
        assert_eq!(b.text(), "bye world");
        assert_eq!(b.head(), 3);
        assert!(!b.has_selection());
    }

    #[test]
    fn left_and_right_collapse_a_selection_to_its_edge() {
        let mut b = buffer("abcdef");
        b.select(1..4, false);
        b.move_left();
        assert_eq!(b.selection(), 1..1);
        b.select(1..4, true);
        b.move_right();
        assert_eq!(b.selection(), 4..4);
    }

    #[test]
    fn extending_keeps_the_anchor_and_can_cross_it() {
        let mut b = buffer("abcdef");
        b.move_to(3, false);
        b.move_to(5, true);
        assert_eq!(b.selection(), 3..5);
        assert!(!b.is_reversed());
        b.move_to(1, true);
        assert_eq!(b.selection(), 1..3);
        assert!(b.is_reversed());
        assert_eq!(b.selected_text(), "bc");
    }

    #[test]
    fn typing_is_undone_a_word_at_a_time() {
        let mut b = buffer("");
        type_str(&mut b, "fix the caret");
        assert!(b.undo());
        assert_eq!(b.text(), "fix the ");
        assert!(b.undo());
        assert_eq!(b.text(), "fix ");
        assert!(b.undo());
        assert_eq!(b.text(), "");
        assert!(!b.undo());
        assert!(b.redo());
        assert!(b.redo());
        assert!(b.redo());
        assert_eq!(b.text(), "fix the caret");
        assert_eq!(b.head(), b.text().len());
        assert!(!b.redo());
    }

    #[test]
    fn moving_the_caret_ends_the_typing_step() {
        let mut b = buffer("");
        type_str(&mut b, "ab");
        b.move_to(1, false);
        b.move_to(2, false);
        type_str(&mut b, "c");
        b.undo();
        assert_eq!(b.text(), "ab");
    }

    #[test]
    fn a_backspace_run_is_one_step_and_restores_the_caret() {
        let mut b = buffer("branch-name");
        for _ in 0..5 {
            b.backspace();
        }
        assert_eq!(b.text(), "branch");
        b.undo();
        assert_eq!(b.text(), "branch-name");
        assert_eq!(b.head(), b.text().len());
    }

    #[test]
    fn a_new_edit_clears_redo() {
        let mut b = buffer("");
        type_str(&mut b, "one");
        b.undo();
        type_str(&mut b, "two");
        assert!(!b.redo());
        assert_eq!(b.text(), "two");
    }

    #[test]
    fn paste_and_cut_are_steps_of_their_own() {
        let mut b = buffer("");
        type_str(&mut b, "a");
        b.insert("pasted", EditKind::Other);
        type_str(&mut b, "z");
        b.undo();
        assert_eq!(b.text(), "apasted");
        b.undo();
        assert_eq!(b.text(), "a");
    }

    #[test]
    fn a_replacement_by_the_app_can_be_undone_back_to_what_was_typed() {
        let mut b = buffer("");
        type_str(&mut b, "my words");
        b.replace_all("feat: generated message");
        assert_eq!(b.text(), "feat: generated message");
        b.undo();
        assert_eq!(b.text(), "my words");
    }

    #[test]
    fn reset_forgets_the_history() {
        let mut b = buffer("");
        type_str(&mut b, "draft");
        b.reset("");
        assert!(!b.can_undo());
        assert_eq!(b.text(), "");
    }

    #[test]
    fn a_single_line_buffer_never_holds_a_newline() {
        let mut b = buffer("");
        b.insert("one\ntwo", EditKind::Other);
        assert_eq!(b.text(), "one two");
        b.reset("x\ny");
        assert_eq!(b.text(), "x y");
        let mut multi = EditBuffer::new(true);
        multi.insert("one\ntwo", EditKind::Other);
        assert_eq!(multi.text(), "one\ntwo");
    }

    #[test]
    fn a_newline_starts_a_new_typing_step() {
        let mut b = EditBuffer::new(true);
        type_str(&mut b, "line");
        b.insert("\n", EditKind::Typing);
        type_str(&mut b, "next");
        b.undo();
        assert_eq!(b.text(), "line\n");
        b.undo();
        assert_eq!(b.text(), "line");
    }

    #[test]
    fn a_composition_is_one_step_and_its_commit_replaces_the_marked_text() {
        let mut b = buffer("x");
        b.compose(None, "n", None);
        b.compose(None, "ni", None);
        b.compose(None, "にほ", Some(6..6));
        assert_eq!(b.text(), "xにほ");
        assert_eq!(b.marked_range(), Some(1..7));
        assert_eq!(b.head(), 7);
        b.insert("日本", EditKind::Composition);
        b.unmark();
        assert_eq!(b.text(), "x日本");
        assert_eq!(b.marked_range(), None);
        b.undo();
        assert_eq!(b.text(), "x");
    }

    #[test]
    fn an_empty_composition_removes_the_marked_text() {
        let mut b = buffer("ab");
        b.compose(None, "´", None);
        assert_eq!(b.text(), "ab´");
        b.compose(None, "", None);
        assert_eq!(b.text(), "ab");
        assert_eq!(b.marked_range(), None);
    }

    #[test]
    fn a_dead_key_accent_commits_as_one_character() {
        let mut b = buffer("caf");
        b.compose(None, "´", None);
        b.insert("é", EditKind::Composition);
        b.unmark();
        assert_eq!(b.text(), "café");
        assert_eq!(b.head(), "café".len());
    }

    #[test]
    fn delete_to_removes_back_to_a_word_start_as_one_step() {
        let mut b = buffer("git commit --amend");
        let target = prev_word_start(b.text(), b.head());
        b.delete_to(target);
        assert_eq!(b.text(), "git commit --");
        b.undo();
        assert_eq!(b.text(), "git commit --amend");
    }

    #[test]
    fn the_history_is_bounded_in_steps_and_bytes() {
        let mut b = buffer("");
        for index in 0..(MAX_UNDO_STEPS + 50) {
            b.insert(&index.to_string(), EditKind::Other);
        }
        let mut steps = 0;
        while b.undo() {
            steps += 1;
        }
        assert_eq!(steps, MAX_UNDO_STEPS);

        let mut big = buffer("");
        let chunk = "x".repeat(MAX_UNDO_BYTES / 16);
        for _ in 0..12 {
            big.insert(&chunk, EditKind::Other);
        }
        let held: usize = big.history.undo.iter().map(|s| s.text.len()).sum();
        assert!(held <= MAX_UNDO_BYTES, "{held}");
    }

    #[test]
    fn a_huge_paste_is_accepted_whole() {
        let mut b = EditBuffer::new(true);
        let line = "0123456789".repeat(10);
        let text = vec![line.as_str(); 20_000].join("\n");
        assert!(b.insert(&text, EditKind::Other));
        assert_eq!(b.text().len(), text.len());
        assert_eq!(prev_grapheme(b.text(), b.text().len()), b.text().len() - 1);
    }
}
