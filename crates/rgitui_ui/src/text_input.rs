//! The text field every form in rgitui types into.
//!
//! Text arrives through gpui's platform input handler ([`EntityInputHandler`],
//! registered by [`element::TextElement`] while the field is focused), so IME
//! composition, dead keys and the emoji picker work as they do in any native
//! field, and a typed character is never also taken as a shortcut. Editing
//! keys are gpui actions bound in the `TextInput` key context (see
//! [`text_input_key_bindings`]); because that context sits deeper than any
//! panel or workspace context, a focused field always wins its own keys:
//! Ctrl+Z undoes typing rather than reaching the workspace's undo.
//!
//! The editing rules (selection, grapheme and word movement, undo history)
//! are in [`editing`], free of gpui and unit-tested there. Geometry (wrapping,
//! caret placement, clicks, scrolling) is in [`element`].

pub mod editing;
mod element;

use std::ops::Range;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    div, px, rems, Action, App, Bounds, ClipboardItem, Context, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point,
    Rems, Render, ScrollEvent, SharedString, Subscription, UTF16Selection, Window,
};
use rgitui_i18n::t;
use rgitui_theme::{rems_from_px, ActiveTheme, Color, Radius};
use unicode_segmentation::UnicodeSegmentation;

use crate::{ContextMenu, ContextMenuItem, Icon, IconButton, IconName, IconSize};
use editing::{EditBuffer, EditKind};
use element::{TextElement, TextLayout};

#[derive(Debug, Clone)]
pub enum TextInputEvent {
    Changed(String),
    Submit,
    /// The input lost focus. Lets a listener flush a pending edit that was
    /// never submitted with Enter, rather than silently discarding it.
    Blurred,
}

impl EventEmitter<TextInputEvent> for TextInput {}

/// The editing commands of a [`TextInput`], bound by [`text_input_key_bindings`].
/// A view that wants to intercept one (the commit panel splits a multi-line
/// paste into summary and description) can `capture_action` it.
pub mod text_actions {
    gpui::actions!(
        text_input,
        [
            Backspace,
            Delete,
            DeleteWordLeft,
            DeleteWordRight,
            DeleteToLineStart,
            DeleteToLineEnd,
            MoveLeft,
            MoveRight,
            MoveUp,
            MoveDown,
            MoveWordLeft,
            MoveWordRight,
            MoveLineStart,
            MoveLineEnd,
            MoveDocStart,
            MoveDocEnd,
            MovePageUp,
            MovePageDown,
            SelectLeft,
            SelectRight,
            SelectUp,
            SelectDown,
            SelectWordLeft,
            SelectWordRight,
            SelectLineStart,
            SelectLineEnd,
            SelectDocStart,
            SelectDocEnd,
            SelectPageUp,
            SelectPageDown,
            SelectAll,
            Copy,
            Cut,
            Paste,
            Undo,
            Redo,
            Newline,
            Cancel,
            ShowCharacterPalette,
        ]
    );
}

use text_actions::*;

/// The caret's on/off period. gpui does not expose the platform's caret
/// blink time; 500ms is Zed's and within a few milliseconds of the Windows
/// (530ms) and macOS defaults.
const BLINK_INTERVAL: Duration = Duration::from_millis(500);

/// How long the caret blinks after the last input before it stays solid.
/// Windows stops caret blinking after five seconds by default; stopping also
/// means an idle focused field does not keep the window repainting.
const BLINK_TIMEOUT: Duration = Duration::from_secs(5);

/// Key bindings for every [`TextInput`], in the `TextInput` key context, with
/// the platform's conventions (Option for words and Command for lines on
/// macOS; Control for words on Windows and Linux). Add them before any user
/// bindings so a user's keymap can still override them.
pub fn text_input_key_bindings() -> Vec<KeyBinding> {
    let field = Some("TextInput");
    let multiline = Some("TextInput && multiline");
    let mut bindings = vec![
        KeyBinding::new("backspace", Backspace, field),
        KeyBinding::new("shift-backspace", Backspace, field),
        KeyBinding::new("delete", Delete, field),
        KeyBinding::new("left", MoveLeft, field),
        KeyBinding::new("right", MoveRight, field),
        KeyBinding::new("shift-left", SelectLeft, field),
        KeyBinding::new("shift-right", SelectRight, field),
        KeyBinding::new("home", MoveLineStart, field),
        KeyBinding::new("end", MoveLineEnd, field),
        KeyBinding::new("shift-home", SelectLineStart, field),
        KeyBinding::new("shift-end", SelectLineEnd, field),
        KeyBinding::new("escape", Cancel, field),
        // Up, Down and the page keys move between rows only where there are
        // rows; in a single-line field they stay with the list or form around
        // it (a palette's results, the commit summary's step to the body).
        KeyBinding::new("up", MoveUp, multiline),
        KeyBinding::new("down", MoveDown, multiline),
        KeyBinding::new("shift-up", SelectUp, multiline),
        KeyBinding::new("shift-down", SelectDown, multiline),
        KeyBinding::new("pageup", MovePageUp, multiline),
        KeyBinding::new("pagedown", MovePageDown, multiline),
        KeyBinding::new("shift-pageup", SelectPageUp, multiline),
        KeyBinding::new("shift-pagedown", SelectPageDown, multiline),
        KeyBinding::new("enter", Newline, multiline),
        KeyBinding::new("shift-enter", Newline, multiline),
    ];
    if cfg!(target_os = "macos") {
        bindings.extend([
            KeyBinding::new("cmd-a", SelectAll, field),
            KeyBinding::new("cmd-c", Copy, field),
            KeyBinding::new("cmd-x", Cut, field),
            KeyBinding::new("cmd-v", Paste, field),
            KeyBinding::new("cmd-z", Undo, field),
            KeyBinding::new("cmd-shift-z", Redo, field),
            KeyBinding::new("alt-left", MoveWordLeft, field),
            KeyBinding::new("alt-right", MoveWordRight, field),
            KeyBinding::new("alt-shift-left", SelectWordLeft, field),
            KeyBinding::new("alt-shift-right", SelectWordRight, field),
            KeyBinding::new("alt-backspace", DeleteWordLeft, field),
            KeyBinding::new("alt-delete", DeleteWordRight, field),
            KeyBinding::new("cmd-left", MoveLineStart, field),
            KeyBinding::new("cmd-right", MoveLineEnd, field),
            KeyBinding::new("cmd-shift-left", SelectLineStart, field),
            KeyBinding::new("cmd-shift-right", SelectLineEnd, field),
            KeyBinding::new("cmd-backspace", DeleteToLineStart, field),
            KeyBinding::new("cmd-delete", DeleteToLineEnd, field),
            KeyBinding::new("ctrl-a", MoveLineStart, field),
            KeyBinding::new("ctrl-e", MoveLineEnd, field),
            KeyBinding::new("ctrl-k", DeleteToLineEnd, field),
            KeyBinding::new("ctrl-h", Backspace, field),
            KeyBinding::new("ctrl-d", Delete, field),
            KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, field),
            KeyBinding::new("cmd-up", MoveDocStart, field),
            KeyBinding::new("cmd-down", MoveDocEnd, field),
            KeyBinding::new("cmd-shift-up", SelectDocStart, field),
            KeyBinding::new("cmd-shift-down", SelectDocEnd, field),
            KeyBinding::new("cmd-home", MoveDocStart, field),
            KeyBinding::new("cmd-end", MoveDocEnd, field),
        ]);
    } else {
        bindings.extend([
            KeyBinding::new("ctrl-a", SelectAll, field),
            KeyBinding::new("ctrl-c", Copy, field),
            KeyBinding::new("ctrl-insert", Copy, field),
            KeyBinding::new("ctrl-x", Cut, field),
            KeyBinding::new("shift-delete", Cut, field),
            KeyBinding::new("ctrl-v", Paste, field),
            KeyBinding::new("shift-insert", Paste, field),
            KeyBinding::new("ctrl-z", Undo, field),
            KeyBinding::new("ctrl-y", Redo, field),
            KeyBinding::new("ctrl-shift-z", Redo, field),
            KeyBinding::new("ctrl-left", MoveWordLeft, field),
            KeyBinding::new("ctrl-right", MoveWordRight, field),
            KeyBinding::new("ctrl-shift-left", SelectWordLeft, field),
            KeyBinding::new("ctrl-shift-right", SelectWordRight, field),
            KeyBinding::new("ctrl-backspace", DeleteWordLeft, field),
            KeyBinding::new("ctrl-delete", DeleteWordRight, field),
            KeyBinding::new("ctrl-home", MoveDocStart, field),
            KeyBinding::new("ctrl-end", MoveDocEnd, field),
            KeyBinding::new("ctrl-shift-home", SelectDocStart, field),
            KeyBinding::new("ctrl-shift-end", SelectDocEnd, field),
        ]);
    }
    bindings
}

/// What an empty [`TextInput`] shows.
enum Placeholder {
    Text(SharedString),
    /// A message key, translated whenever the input renders, so the
    /// placeholder follows a language change without its owner doing anything.
    Message(&'static str),
}

/// Where a movement goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    DocStart,
    DocEnd,
    Up,
    Down,
    PageUp,
    PageDown,
}

/// What a press-and-drag selects by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Granularity {
    Grapheme,
    Word,
    Line,
}

/// A selection being made with the mouse.
#[derive(Debug, Clone)]
struct Drag {
    granularity: Granularity,
    /// What the press itself selected; the drag extends from it.
    origin: Range<usize>,
}

/// The caret's blink cycle. Runs only while the field is focused in an active
/// window, restarts solid on every input, and stops (solid) after
/// [`BLINK_TIMEOUT`], so an idle field schedules nothing.
#[derive(Debug, Default)]
struct Blink {
    /// Bumped to cancel the pending timer.
    epoch: usize,
    running: bool,
    hidden: bool,
    toggles_left: u32,
}

const BLINK_TOGGLES: u32 = (BLINK_TIMEOUT.as_millis() / BLINK_INTERVAL.as_millis()) as u32 / 2 * 2;

pub struct TextInput {
    buffer: EditBuffer,
    placeholder: Placeholder,
    focus_handle: FocusHandle,
    masked: bool,
    font_size: Option<Rems>,
    compact: bool,
    disabled: bool,
    read_only: bool,
    invalid: bool,
    clear_on_escape: bool,
    clearable: bool,
    leading_icon: Option<IconName>,
    min_lines: usize,
    max_lines: usize,
    /// Geometry of the last paint.
    layout: Option<TextLayout>,
    scroll: Point<Pixels>,
    /// Bring the caret into view on the next paint. Set by edits and caret
    /// moves, not by wheel scrolling.
    autoscroll: bool,
    /// The x Up and Down aim for, kept across rows of different lengths.
    goal_x: Option<Pixels>,
    /// At a soft wrap, draw the caret at the end of the upper row.
    upstream: bool,
    drag: Option<Drag>,
    /// Where the right-click menu is open.
    menu_at: Option<Point<Pixels>>,
    blink: Blink,
    /// Focus and window-activation listeners, registered on the first render
    /// because they need a `Window`. Dropping them unsubscribes.
    subscriptions: Vec<Subscription>,
}

impl TextInput {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            buffer: EditBuffer::new(false),
            placeholder: Placeholder::Text(SharedString::default()),
            focus_handle: cx.focus_handle().tab_stop(true),
            masked: false,
            font_size: None,
            compact: false,
            disabled: false,
            read_only: false,
            invalid: false,
            clear_on_escape: false,
            clearable: false,
            leading_icon: None,
            min_lines: 3,
            max_lines: 10,
            layout: None,
            scroll: Point::default(),
            autoscroll: true,
            goal_x: None,
            upstream: false,
            drag: None,
            menu_at: None,
            blink: Blink::default(),
            subscriptions: Vec::new(),
        }
    }

    /// A multi-line field: Enter inserts a line break, text wraps at the
    /// field's width, and the field grows with its text up to its maximum
    /// height (see [`Self::set_line_limits`]) and then scrolls.
    pub fn multiline(mut self) -> Self {
        self.buffer.set_multiline(true);
        self
    }

    /// Shows a bullet per character, and disables copy and cut, for a secret.
    pub fn set_masked(&mut self, masked: bool) {
        self.masked = masked;
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// Replaces the text, as a fresh start: the caret goes to the end and the
    /// undo history is cleared. A single-line field keeps the value's first
    /// line (a pasted value is flattened instead; see [`editing::sanitize`]).
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        let text = if self.buffer.is_multiline() {
            text.as_str()
        } else {
            text.lines().next().unwrap_or_default()
        };
        self.buffer.reset(text);
        self.after_programmatic_change(cx);
    }

    /// Replaces the text as one step the user can undo, for text the app
    /// writes on the user's behalf (a generated commit message).
    pub fn set_text_undoable(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.buffer.replace_all(&text.into());
        self.after_programmatic_change(cx);
    }

    /// Puts `text` in place of the selection, as a paste does: one undoable
    /// step, listeners told, the caret after it. For a view that intercepts a
    /// paste to route part of it elsewhere.
    pub fn insert_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |buffer| buffer.insert(text, EditKind::Other));
    }

    /// Show `placeholder` verbatim when empty. For an example value such as a
    /// URL or a path; use [`Self::set_placeholder_message`] for prose.
    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>) {
        self.placeholder = Placeholder::Text(placeholder.into());
    }

    /// Show the message `key` in the active language when empty. Pass a key
    /// from `rgitui_i18n::key!` so it is checked at compile time.
    pub fn set_placeholder_message(&mut self, key: &'static str) {
        self.placeholder = Placeholder::Message(key);
    }

    /// Draw the text at `size` instead of the default body size. In rems, so
    /// it follows the UI font size: `rems_from_px(12.)` for 12px at the
    /// default size.
    pub fn set_font_size(&mut self, size: Rems) {
        self.font_size = Some(size);
    }

    /// Use the compact single-line treatment for dense toolbar and filter rows.
    pub fn set_compact(&mut self, compact: bool) {
        self.compact = compact;
    }

    /// A disabled field takes no input and is skipped by Tab.
    pub fn set_disabled(&mut self, disabled: bool) {
        self.disabled = disabled;
        self.focus_handle = self.focus_handle.clone().tab_stop(!disabled);
    }

    /// A read-only field can be focused, selected and copied, not edited.
    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    /// Marks the value as rejected: the border takes the error colour. Pair
    /// it with a message under the field saying what is wrong.
    pub fn set_invalid(&mut self, invalid: bool, cx: &mut Context<Self>) {
        if self.invalid != invalid {
            self.invalid = invalid;
            cx.notify();
        }
    }

    /// For a filter: Escape in a non-empty field clears it (as one undoable
    /// step) instead of passing on to close whatever the field sits in; a
    /// second Escape then does that.
    pub fn set_clear_on_escape(&mut self, clear_on_escape: bool) {
        self.clear_on_escape = clear_on_escape;
    }

    /// For a filter: a clear button at the end of a non-empty field.
    pub fn set_clearable(&mut self, clearable: bool) {
        self.clearable = clearable;
    }

    /// An icon at the start of the field, inside its border: a magnifier for a
    /// search or filter.
    pub fn set_leading_icon(&mut self, icon: IconName) {
        self.leading_icon = Some(icon);
    }

    /// The rows a multi-line field shows when it holds less text, and the most
    /// it grows to before scrolling.
    pub fn set_line_limits(&mut self, min_lines: usize, max_lines: usize) {
        self.min_lines = min_lines.max(1);
        self.max_lines = max_lines.max(self.min_lines);
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.buffer.reset("");
        self.after_programmatic_change(cx);
    }

    /// Select the whole text, with the cursor at the end, so typing replaces
    /// it. For fields that open pre-filled with a value the user usually
    /// changes, such as a rename.
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.buffer.select_all();
        self.autoscroll = true;
        cx.notify();
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.text().is_empty()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
    }

    fn after_programmatic_change(&mut self, cx: &mut Context<Self>) {
        self.goal_x = None;
        self.upstream = false;
        self.autoscroll = true;
        self.drag = None;
        cx.notify();
    }

    fn editable(&self) -> bool {
        !self.disabled && !self.read_only
    }

    /// Bookkeeping after anything the user did: the caret shows solid and
    /// comes into view, and listeners hear about a changed text.
    fn after_input(&mut self, changed: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.autoscroll = true;
        self.restart_blink(cx);
        if changed {
            window.notify_text_input_changed(&self.focus_handle);
            cx.emit(TextInputEvent::Changed(self.buffer.text().to_string()));
        }
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut EditBuffer) -> bool,
    ) {
        if !self.editable() {
            return;
        }
        let changed = edit(&mut self.buffer);
        self.goal_x = None;
        self.upstream = false;
        self.after_input(changed, window, cx);
    }

    // ---- display text (masking) -------------------------------------------

    const MASK: &'static str = "•";

    fn display_text(&self) -> SharedString {
        if self.masked {
            Self::MASK
                .repeat(self.buffer.text().graphemes(true).count())
                .into()
        } else {
            SharedString::from(self.buffer.text().to_string())
        }
    }

    /// The display offset of a text offset.
    fn display_offset(&self, offset: usize) -> usize {
        if self.masked {
            let text = self.buffer.text();
            text[..offset.min(text.len())].graphemes(true).count() * Self::MASK.len()
        } else {
            offset
        }
    }

    /// The text offset of a display offset.
    fn text_offset(&self, offset: usize) -> usize {
        if self.masked {
            let count = offset / Self::MASK.len();
            let text = self.buffer.text();
            text.grapheme_indices(true)
                .nth(count)
                .map_or(text.len(), |(index, _)| index)
        } else {
            offset
        }
    }

    fn display_range(&self, range: &Range<usize>) -> Range<usize> {
        self.display_offset(range.start)..self.display_offset(range.end)
    }

    // ---- frame plumbing -----------------------------------------------------

    fn font_size(&self, window: &Window) -> Pixels {
        self.font_size
            .unwrap_or(rems(0.875))
            .to_pixels(window.rem_size())
    }

    fn line_height(&self, window: &Window) -> Pixels {
        self.font_size(window) + px(6.)
    }

    fn snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> element::Snapshot {
        let colors = cx.colors();
        let text_color = if self.disabled {
            colors.text_disabled
        } else {
            colors.text
        };
        let focused = self.focus_handle.is_focused(window) && !self.disabled;
        element::Snapshot {
            display_text: self.display_text(),
            selection: self.display_range(&self.buffer.selection()),
            caret: self.display_offset(self.buffer.head()),
            upstream: self.upstream,
            marked: self
                .buffer
                .marked_range()
                .map(|range| self.display_range(&range)),
            focused,
            caret_visible: !self.blink.hidden && window.is_window_active(),
            multiline: self.buffer.is_multiline(),
            min_lines: self.min_lines,
            max_lines: self.max_lines,
            font_size: self.font_size(window),
            line_height: self.line_height(window),
            text_color,
            caret_color: colors.text_accent,
            selection_color: gpui::Hsla {
                a: 0.3,
                ..colors.text_accent
            },
            scrollbar_color: colors.scrollbar_thumb_background,
            scroll: self.scroll,
            autoscroll: self.autoscroll,
            dragging: self.drag.is_some(),
        }
    }

    fn store_layout(&mut self, layout: TextLayout) {
        self.scroll = layout.scroll;
        self.autoscroll = false;
        self.layout = Some(layout);
    }

    // ---- caret blink ----------------------------------------------------------

    fn start_blink(&mut self, cx: &mut Context<Self>) {
        self.blink.running = true;
        self.restart_blink(cx);
    }

    fn stop_blink(&mut self, cx: &mut Context<Self>) {
        self.blink.running = false;
        self.blink.epoch += 1;
        if self.blink.hidden {
            self.blink.hidden = false;
            cx.notify();
        }
    }

    /// Shows the caret and starts a fresh blink cycle after it.
    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.blink.epoch += 1;
        self.blink.hidden = false;
        self.blink.toggles_left = BLINK_TOGGLES;
        if self.blink.running {
            self.schedule_blink(self.blink.epoch, cx);
        }
    }

    fn schedule_blink(&mut self, epoch: usize, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BLINK_INTERVAL).await;
            this.update(cx, |this, cx| this.blink_tick(epoch, cx)).ok();
        })
        .detach();
    }

    fn blink_tick(&mut self, epoch: usize, cx: &mut Context<Self>) {
        if epoch != self.blink.epoch || !self.blink.running || self.blink.toggles_left == 0 {
            return;
        }
        self.blink.toggles_left -= 1;
        self.blink.hidden = !self.blink.hidden;
        cx.notify();
        if self.blink.toggles_left > 0 {
            self.schedule_blink(epoch, cx);
        }
    }

    fn register_listeners(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.focus_handle.clone();
        self.subscriptions
            .push(cx.on_focus(&handle, window, |this, window, cx| {
                this.autoscroll = true;
                if window.is_window_active() {
                    this.start_blink(cx);
                }
                cx.notify();
            }));
        self.subscriptions
            .push(cx.on_blur(&handle, window, |this, _window, cx| {
                this.stop_blink(cx);
                this.drag = None;
                // A single-line field shows the start of its value when the user
                // moves on, as browsers do: a summary scrolled to its end reads as
                // a fragment from the middle of a sentence.
                if !this.buffer.is_multiline() {
                    this.scroll.x = px(0.);
                }
                cx.notify();
            }));
        self.subscriptions.push(
            cx.on_focus_out(&handle, window, |_this, _event, _window, cx| {
                cx.emit(TextInputEvent::Blurred);
            }),
        );
        self.subscriptions
            .push(cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() && this.focus_handle.is_focused(window) {
                    this.start_blink(cx);
                } else {
                    this.stop_blink(cx);
                }
                cx.notify();
            }));
        if handle.is_focused(window) && window.is_window_active() {
            self.start_blink(cx);
        }
    }

    // ---- movement -------------------------------------------------------------

    fn word_right(text: &str, offset: usize) -> usize {
        if cfg!(target_os = "macos") {
            editing::next_word_end(text, offset)
        } else {
            editing::next_word_start(text, offset)
        }
    }

    /// The text offset `motion` leads to from the caret, and whether the caret
    /// belongs at the end of a wrapped row there.
    fn target(&mut self, motion: Motion) -> (usize, bool) {
        if matches!(
            motion,
            Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown
        ) {
            return self.vertical_target(motion);
        }
        let text = self.buffer.text();
        let head = self.buffer.head();
        match motion {
            Motion::Left => (editing::prev_grapheme(text, head), false),
            Motion::Right => (editing::next_grapheme(text, head), false),
            Motion::WordLeft => (editing::prev_word_start(text, head), false),
            Motion::WordRight => (Self::word_right(text, head), false),
            Motion::DocStart => (0, false),
            Motion::DocEnd => (text.len(), false),
            Motion::LineStart | Motion::LineEnd if !self.buffer.is_multiline() => {
                let end = motion == Motion::LineEnd;
                (if end { text.len() } else { 0 }, false)
            }
            Motion::LineStart | Motion::LineEnd => {
                let Some(layout) = &self.layout else {
                    return if motion == Motion::LineEnd {
                        (editing::line_end(text, head), false)
                    } else {
                        (editing::line_start(text, head), false)
                    };
                };
                let row = layout.row_for(self.display_offset(head), self.upstream);
                let range = layout.row_range(row);
                if motion == Motion::LineEnd {
                    (self.text_offset(range.end), layout.row_wraps(row))
                } else {
                    (self.text_offset(range.start), false)
                }
            }
            Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown => (head, false),
        }
    }

    fn vertical_target(&mut self, motion: Motion) -> (usize, bool) {
        let head = self.buffer.head();
        let text_len = self.buffer.text().len();
        let Some(layout) = &self.layout else {
            return (head, false);
        };
        let display_head = self.display_offset(head);
        let row = layout.row_for(display_head, self.upstream);
        let x = *self
            .goal_x
            .get_or_insert_with(|| layout.position_for(display_head, self.upstream).x);
        let step = match motion {
            Motion::PageUp | Motion::PageDown => layout.visible_rows().saturating_sub(1).max(1),
            _ => 1,
        };
        let up = matches!(motion, Motion::Up | Motion::PageUp);
        if up && row == 0 {
            return (0, false);
        }
        if !up && row + 1 >= layout.row_count() {
            return (text_len, false);
        }
        let target_row = if up {
            row.saturating_sub(step)
        } else {
            (row + step).min(layout.row_count() - 1)
        };
        let (offset, upstream) = layout.offset_in_row(target_row, x);
        (self.text_offset(offset), upstream)
    }

    fn motion(
        &mut self,
        motion: Motion,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        let vertical = matches!(
            motion,
            Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown
        );
        if !vertical {
            self.goal_x = None;
        }
        if !extend && self.buffer.has_selection() && matches!(motion, Motion::Left | Motion::Right)
        {
            if motion == Motion::Left {
                self.buffer.move_left();
            } else {
                self.buffer.move_right();
            }
            self.upstream = false;
        } else {
            let (target, upstream) = self.target(motion);
            self.buffer.move_to(target, extend);
            self.upstream = upstream;
        }
        self.after_input(false, window, cx);
    }

    // ---- mouse ----------------------------------------------------------------

    fn offset_at(&self, position: Point<Pixels>) -> (usize, bool) {
        let Some(layout) = &self.layout else {
            return (self.buffer.text().len(), false);
        };
        let (display, upstream) = layout.offset_for_point(position);
        (self.text_offset(display), upstream)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        window.focus(&self.focus_handle, cx);
        window.request_virtual_keyboard();
        let (offset, upstream) = self.offset_at(event.position);
        let text = self.buffer.text();
        self.goal_x = None;
        self.upstream = upstream;

        let (granularity, origin) = match event.click_count {
            2 => (Granularity::Word, editing::word_range_at(text, offset)),
            n if n >= 3 => {
                let range = if self.buffer.is_multiline() {
                    editing::line_range_at(text, offset)
                } else {
                    0..text.len()
                };
                (Granularity::Line, range)
            }
            _ => (Granularity::Grapheme, offset..offset),
        };

        if event.modifiers.shift && granularity == Granularity::Grapheme {
            self.buffer.move_to(offset, true);
            let anchor = self.buffer.anchor();
            self.drag = Some(Drag {
                granularity,
                origin: anchor..anchor,
            });
        } else {
            self.buffer.select(origin.clone(), false);
            self.drag = Some(Drag {
                granularity,
                origin,
            });
        }
        self.after_input(false, window, cx);
    }

    /// A right click opens the editing menu, on the selection when it is made
    /// inside one and at the clicked place otherwise.
    fn on_right_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        // The menu is the field's own: not also the one of the row it is in.
        cx.stop_propagation();
        window.focus(&self.focus_handle, cx);
        let (offset, upstream) = self.offset_at(event.position);
        let selection = self.buffer.selection();
        if !(selection.start..=selection.end).contains(&offset) {
            self.buffer.move_to(offset, false);
            self.upstream = upstream;
            self.goal_x = None;
        }
        self.menu_at = Some(event.position);
        self.after_input(false, window, cx);
    }

    /// The X11 and Wayland convention: a middle click inserts what was last
    /// selected, in any application.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn on_middle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable() {
            return;
        }
        cx.stop_propagation();
        window.focus(&self.focus_handle, cx);
        let (offset, upstream) = self.offset_at(event.position);
        self.buffer.move_to(offset, false);
        self.upstream = upstream;
        self.goal_x = None;
        let text = cx.read_from_primary().and_then(|item| item.text());
        self.edit(window, cx, |buffer| {
            buffer.insert(&text.unwrap_or_default(), EditKind::Other)
        });
    }

    fn drag_to(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.clone() else {
            return;
        };
        let (offset, upstream) = self.offset_at(position);
        let text = self.buffer.text();
        let target = match drag.granularity {
            Granularity::Grapheme => offset..offset,
            Granularity::Word => editing::word_range_at(text, offset),
            Granularity::Line if self.buffer.is_multiline() => editing::line_range_at(text, offset),
            Granularity::Line => 0..text.len(),
        };
        let (range, reversed) = if target.start < drag.origin.start {
            (target.start..drag.origin.end, true)
        } else {
            (drag.origin.start..target.end.max(drag.origin.end), false)
        };
        let before = (self.buffer.anchor(), self.buffer.head());
        self.buffer.select(range, reversed);
        self.upstream = upstream;
        if before != (self.buffer.anchor(), self.buffer.head()) {
            self.after_input(false, window, cx);
        }
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            if !self.masked && self.buffer.has_selection() {
                cx.write_to_primary(ClipboardItem::new_string(
                    self.buffer.selected_text().to_string(),
                ));
            }
            cx.notify();
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = &self.layout else {
            return;
        };
        if !self.buffer.is_multiline() {
            return;
        }
        let delta = event.delta.pixel_delta(layout.line_height);
        let max = (layout.content_height() - layout.bounds.size.height).max(px(0.));
        let next = (self.scroll.y - delta.y).clamp(px(0.), max);
        // Only take the wheel while there is somewhere to scroll, so a field
        // at its end hands the gesture to the panel around it.
        if next != self.scroll.y {
            self.scroll.y = next;
            self.autoscroll = false;
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// The editing menu. Its entries go through the field's own actions, so a
    /// view that captures one (see [`text_actions`]) handles it here too.
    fn render_menu(&self, position: Point<Pixels>, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.buffer.has_selection();
        let copyable = selected && !self.masked;
        let entry = |label: SharedString, enabled: bool, action: Box<dyn Action>| {
            let input = cx.weak_entity();
            ContextMenuItem::new(label)
                .disabled(!enabled)
                .on_click(move |_, window, cx| {
                    input
                        .update(cx, |input, cx| {
                            input.menu_at = None;
                            window.focus(&input.focus_handle, cx);
                            cx.notify();
                        })
                        .ok();
                    window.dispatch_action(action.boxed_clone(), cx);
                })
        };
        let menu = ContextMenu::new()
            .item(entry(
                t!("common.undo"),
                self.editable() && self.buffer.can_undo(),
                Box::new(Undo),
            ))
            .separator()
            .item(entry(
                t!("text_input.menu.cut"),
                copyable && self.editable(),
                Box::new(Cut),
            ))
            .item(entry(t!("text_input.menu.copy"), copyable, Box::new(Copy)))
            .item(entry(
                t!("text_input.menu.paste"),
                self.editable(),
                Box::new(Paste),
            ))
            .separator()
            .item(entry(
                t!("text_input.menu.select_all"),
                !self.is_empty(),
                Box::new(SelectAll),
            ));
        let input = cx.weak_entity();
        menu.open_at(position, move |_, cx| {
            input
                .update(cx, |input, cx| {
                    input.menu_at = None;
                    cx.notify();
                })
                .ok();
        })
    }

    // ---- clipboard and history ------------------------------------------------

    fn copy_selection(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if self.masked || !self.buffer.has_selection() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.buffer.selected_text().to_string(),
        ));
    }

    fn cut_selection(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.masked || !self.buffer.has_selection() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.buffer.selected_text().to_string(),
        ));
        self.edit(window, cx, |buffer| {
            buffer.replace(buffer.selection(), "", EditKind::Other)
        });
    }

    fn paste_clipboard(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        self.edit(window, cx, |buffer| buffer.insert(&text, EditKind::Other));
    }

    fn undo_edit(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, EditBuffer::undo);
    }

    fn redo_edit(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, EditBuffer::redo);
    }

    fn escape(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.clear_on_escape && !self.is_empty() && self.editable() {
            self.edit(window, cx, |buffer| buffer.replace_all(""));
        } else {
            cx.propagate();
        }
    }

    fn clear_from_button(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |buffer| buffer.replace_all(""));
        window.focus(&self.focus_handle, cx);
    }

    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = editing::prev_word_start(self.buffer.text(), self.buffer.head());
        self.edit(window, cx, |buffer| buffer.delete_to(target));
    }

    fn delete_word_right(
        &mut self,
        _: &DeleteWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = Self::word_right(self.buffer.text(), self.buffer.head());
        self.edit(window, cx, |buffer| buffer.delete_to(target));
    }

    fn delete_to_line_start(
        &mut self,
        _: &DeleteToLineStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (target, _) = self.target(Motion::LineStart);
        self.edit(window, cx, |buffer| buffer.delete_to(target));
    }

    fn delete_to_line_end(
        &mut self,
        _: &DeleteToLineEnd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (target, _) = self.target(Motion::LineEnd);
        self.edit(window, cx, |buffer| buffer.delete_to(target));
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // Enter in a single-line field submits it. It reaches here only when no
        // binding took it first: a dialog's Confirm handles Enter itself.
        let keystroke = &event.keystroke;
        if keystroke.key == "enter"
            && !self.buffer.is_multiline()
            && !self.disabled
            && self.buffer.marked_range().is_none()
            && !keystroke.modifiers.control
            && !keystroke.modifiers.platform
            && !keystroke.modifiers.alt
        {
            cx.emit(TextInputEvent::Submit);
        }
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.buffer.text();
        let range = editing::range_from_utf16(text, &range_utf16);
        actual_range.replace(editing::range_to_utf16(text, &range));
        Some(text[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: editing::range_to_utf16(self.buffer.text(), &self.buffer.selection()),
            reversed: self.buffer.is_reversed(),
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = editing::range_from_utf16(self.buffer.text(), &range_utf16);
        self.buffer.select(range, false);
        self.autoscroll = true;
        cx.notify();
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.buffer
            .marked_range()
            .map(|range| editing::range_to_utf16(self.buffer.text(), &range))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.unmark();
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.edit(window, cx, |buffer| buffer.insert(&text, EditKind::Other));
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composing = self.buffer.marked_range().is_some();
        // Some platforms also deliver Tab, Enter or Escape as text. Those keys
        // move focus, submit or cancel; typing them never inserts anything.
        if !composing && !text.is_empty() && text.chars().all(char::is_control) {
            return;
        }
        let kind = if composing {
            EditKind::Composition
        } else {
            EditKind::Typing
        };
        let range = range_utf16.map(|range| editing::range_from_utf16(self.buffer.text(), &range));
        self.edit(window, cx, |buffer| {
            let changed = match range {
                Some(range) => buffer.replace(range, text, kind),
                None => buffer.insert(text, kind),
            };
            if composing {
                buffer.unmark();
            }
            changed
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable() {
            return;
        }
        let range = range_utf16.map(|range| editing::range_from_utf16(self.buffer.text(), &range));
        let selected =
            new_selected_range_utf16.map(|range| editing::range_from_utf16(new_text, &range));
        self.buffer.compose(range, new_text, selected);
        self.goal_x = None;
        self.upstream = false;
        self.after_input(true, window, cx);
        window.invalidate_character_coordinates();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let range = editing::range_from_utf16(self.buffer.text(), &range_utf16);
        let start = layout.position_for(self.display_offset(range.start), false);
        let end = layout.position_for(self.display_offset(range.end), true);
        let origin = layout.bounds.origin - layout.scroll;
        let end_x = if end.y == start.y { end.x } else { start.x };
        Some(Bounds::from_corners(
            origin + start,
            origin
                + gpui::point(
                    end_x.max(start.x + element::CARET_WIDTH),
                    start.y + layout.line_height,
                ),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        let Some(layout) = self.layout.as_ref() else {
            return Vec::new();
        };
        let range = editing::range_from_utf16(self.buffer.text(), &range_utf16);
        let origin = layout.bounds.origin - layout.scroll;
        layout
            .range_rects(&self.display_range(&range), px(0.))
            .into_iter()
            .map(|rect| Bounds {
                origin: rect.origin + origin,
                size: rect.size,
            })
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.layout.as_ref()?;
        let (offset, _) = self.offset_at(point);
        Some(editing::offset_to_utf16(self.buffer.text(), offset))
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.buffer.text().encode_utf16().count())
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.editable()
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.subscriptions.is_empty() {
            self.register_listeners(window, cx);
        }
        let colors = cx.colors();
        let is_focused = self.focus_handle.is_focused(window);
        let multiline = self.buffer.is_multiline();
        let inactive = self.disabled || self.read_only;
        let border_color = if self.invalid && !self.disabled {
            cx.status().error
        } else if is_focused && !self.disabled {
            colors.border_focused
        } else {
            colors.border
        };
        // Hover only firms up the resting border. Using the focus colour here
        // made a hovered field look focused, so two fields could appear to own
        // the caret at once.
        let hover_border = colors.border_focused.opacity(0.5);
        // The field keeps its background when focused: the focus border is the
        // signal, and a background swap made the text appear to jump.
        let bg = if inactive {
            colors.element_disabled
        } else {
            colors.editor_background
        };
        let font_size = self.font_size(window);
        let line_height = self.line_height(window);
        let show_placeholder = self.is_empty() && self.buffer.marked_range().is_none();
        let placeholder: SharedString = match &self.placeholder {
            Placeholder::Text(text) => text.clone(),
            Placeholder::Message(key) => rgitui_i18n::translate(key),
        };
        let placeholder_color = if self.disabled {
            colors.text_disabled
        } else {
            Color::Placeholder.color(cx)
        };
        let show_clear = self.clearable && !self.is_empty() && self.editable();

        let min_h = if multiline {
            rems_from_px(0.)
        } else if self.compact {
            rems_from_px(24.0)
        } else {
            rems_from_px(32.0)
        };

        let text_area = div()
            .relative()
            .flex_1()
            .min_w_0()
            .child(TextElement { input: cx.entity() })
            .when(show_placeholder && !placeholder.is_empty(), |el| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .text_color(placeholder_color)
                        .when(!multiline, |el| {
                            el.whitespace_nowrap().overflow_hidden().text_ellipsis()
                        })
                        .child(placeholder),
                )
            });

        div()
            .id(if multiline {
                "native-text-area"
            } else {
                "native-text-input"
            })
            // Lets keybindings exclude text fields with `!TextInput`, so an
            // unmodified single-key shortcut cannot steal a typed character.
            .key_context(if multiline {
                "TextInput multiline"
            } else {
                "TextInput"
            })
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(
                cx.listener(|this, _: &MoveLeft, w, cx| this.motion(Motion::Left, false, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveRight, w, cx| this.motion(Motion::Right, false, w, cx)),
            )
            .on_action(cx.listener(|this, _: &MoveUp, w, cx| this.motion(Motion::Up, false, w, cx)))
            .on_action(
                cx.listener(|this, _: &MoveDown, w, cx| this.motion(Motion::Down, false, w, cx)),
            )
            .on_action(cx.listener(|this, _: &MoveWordLeft, w, cx| {
                this.motion(Motion::WordLeft, false, w, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveWordRight, w, cx| {
                this.motion(Motion::WordRight, false, w, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveLineStart, w, cx| {
                this.motion(Motion::LineStart, false, w, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveLineEnd, w, cx| {
                this.motion(Motion::LineEnd, false, w, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveDocStart, w, cx| {
                this.motion(Motion::DocStart, false, w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &MoveDocEnd, w, cx| {
                    this.motion(Motion::DocEnd, false, w, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &MovePageUp, w, cx| {
                    this.motion(Motion::PageUp, false, w, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &MovePageDown, w, cx| {
                this.motion(Motion::PageDown, false, w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SelectLeft, w, cx| this.motion(Motion::Left, true, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectRight, w, cx| this.motion(Motion::Right, true, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectUp, w, cx| this.motion(Motion::Up, true, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectDown, w, cx| this.motion(Motion::Down, true, w, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectWordLeft, w, cx| {
                this.motion(Motion::WordLeft, true, w, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectWordRight, w, cx| {
                this.motion(Motion::WordRight, true, w, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectLineStart, w, cx| {
                this.motion(Motion::LineStart, true, w, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectLineEnd, w, cx| {
                this.motion(Motion::LineEnd, true, w, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectDocStart, w, cx| {
                this.motion(Motion::DocStart, true, w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SelectDocEnd, w, cx| {
                    this.motion(Motion::DocEnd, true, w, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &SelectPageUp, w, cx| {
                    this.motion(Motion::PageUp, true, w, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &SelectPageDown, w, cx| {
                this.motion(Motion::PageDown, true, w, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectAll, w, cx| {
                this.buffer.select_all();
                this.after_input(false, w, cx);
            }))
            .on_action(
                cx.listener(|this, _: &Backspace, w, cx| this.edit(w, cx, EditBuffer::backspace)),
            )
            .on_action(cx.listener(|this, _: &Delete, w, cx| this.edit(w, cx, EditBuffer::delete)))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::delete_to_line_start))
            .on_action(cx.listener(Self::delete_to_line_end))
            .on_action(cx.listener(|this, _: &Newline, w, cx| {
                this.edit(w, cx, |buffer| buffer.insert("\n", EditKind::Typing));
            }))
            .on_action(cx.listener(Self::copy_selection))
            .on_action(cx.listener(Self::cut_selection))
            .on_action(cx.listener(Self::paste_clipboard))
            .on_action(cx.listener(Self::undo_edit))
            .on_action(cx.listener(Self::redo_edit))
            .on_action(cx.listener(Self::escape))
            .on_action(cx.listener(|_, _: &ShowCharacterPalette, window, _| {
                window.show_character_palette();
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_mouse_down))
            .map(|el| {
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                let el =
                    el.on_mouse_down(MouseButton::Middle, cx.listener(Self::on_middle_mouse_down));
                el
            })
            .on_scroll(cx.listener(Self::on_scroll))
            .relative()
            .flex()
            .flex_row()
            .when(multiline, |el| el.items_start())
            .when(!multiline, |el| el.items_center())
            .gap_1()
            .w_full()
            .min_h(min_h)
            .px(if self.compact { px(8.) } else { px(10.) })
            .py(if self.compact { px(2.) } else { px(5.) })
            .rounded(Radius::SMALL)
            .border_1()
            .border_color(border_color)
            .bg(bg)
            .when(!is_focused && !inactive && !self.invalid, move |el| {
                el.hover(move |s| s.border_color(hover_border))
            })
            .when(self.disabled, |el| el.cursor_not_allowed())
            .when(!self.disabled, |el| el.cursor_text())
            .text_size(font_size)
            .line_height(line_height)
            .text_color(if self.disabled {
                colors.text_disabled
            } else {
                colors.text
            })
            .overflow_hidden()
            .when_some(self.leading_icon, |el, icon| {
                el.gap_2()
                    .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
            })
            .child(text_area)
            .when_some(self.menu_at, |el, position| {
                el.child(self.render_menu(position, cx))
            })
            .when(show_clear, |el| {
                el.child(
                    IconButton::new("text-input-clear", IconName::X)
                        .size(crate::ButtonSize::None)
                        .color(Color::Muted)
                        .tooltip(t!("common.clear"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.clear_from_button(window, cx);
                        })),
                )
            })
    }
}

#[cfg(test)]
mod view_tests;
