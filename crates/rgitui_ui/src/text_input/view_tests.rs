//! The field driven the way a user drives it: keystrokes through the keymap,
//! characters through the platform input handler, clicks against shaped
//! text. The pure editing rules are tested in [`super::editing`].

use gpui::prelude::*;
use gpui::{
    actions, div, point, px, ClipboardItem, Context, Entity, KeyBinding, MouseButton,
    MouseDownEvent, Pixels, Point, Render, Window,
};
use rgitui_test_support::ViewTest;

use super::{text_input_key_bindings, TextInput, TextInputEvent};

actions!(text_input_test, [OuterUndo, OuterCancel]);

/// The field under a root that, like the workspace, binds the same keys to
/// something else: Ctrl+Z to undoing a commit, Escape to closing an overlay.
struct Host {
    input: Entity<TextInput>,
    outer_undo: usize,
    outer_cancel: usize,
    submits: usize,
}

fn primary(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

impl Host {
    fn build(multiline: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut bindings = text_input_key_bindings();
        bindings.push(KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-z"
            } else {
                "ctrl-z"
            },
            OuterUndo,
            Some("Workspace"),
        ));
        bindings.push(KeyBinding::new("escape", OuterCancel, Some("Workspace")));
        cx.bind_keys(bindings);
        let input = cx.new(|cx| {
            let input = TextInput::new(cx);
            if multiline {
                input.multiline()
            } else {
                input
            }
        });
        cx.subscribe(&input, |this: &mut Self, _, event: &TextInputEvent, _| {
            if let TextInputEvent::Submit = event {
                this.submits += 1;
            }
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        Self {
            input,
            outer_undo: 0,
            outer_cancel: 0,
            submits: 0,
        }
    }

    fn single(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(false, window, cx)
    }

    fn multi(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(true, window, cx)
    }
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("Workspace")
            .on_action(cx.listener(|this, _: &OuterUndo, _, _| this.outer_undo += 1))
            .on_action(cx.listener(|this, _: &OuterCancel, _, _| this.outer_cancel += 1))
            .size_full()
            .p_4()
            .child(div().w(px(240.)).child(self.input.clone()))
    }
}

fn open(build: fn(&mut Window, &mut Context<Host>) -> Host) -> ViewTest<Host> {
    let mut host = ViewTest::open(build);
    host.draw();
    host
}

fn text(host: &ViewTest<Host>) -> String {
    host.read(|host, cx| host.input.read(cx).text().to_string())
}

fn selection(host: &ViewTest<Host>) -> std::ops::Range<usize> {
    host.read(|host, cx| host.input.read(cx).buffer.selection())
}

/// Window position of the caret for `offset`, from the field's last paint.
fn point_for(host: &ViewTest<Host>, offset: usize) -> Point<Pixels> {
    host.read(|host, cx| {
        let input = host.input.read(cx);
        let layout = input.layout.as_ref().expect("the field was painted");
        let local = layout.position_for(offset, false);
        layout.bounds.origin - layout.scroll + local + point(px(0.5), layout.line_height / 2.)
    })
}

#[test]
fn typed_characters_arrive_through_the_input_handler() {
    let mut host = open(Host::single);
    host.simulate_input("naïve漢");
    assert_eq!(text(&host), "naïve漢");
}

#[test]
fn undo_in_a_field_undoes_typing_and_never_reaches_the_workspace() {
    let mut host = open(Host::single);
    host.simulate_input("wip");
    host.simulate_keystroke(&primary("z"));
    assert_eq!(text(&host), "");
    assert_eq!(
        host.read(|host, _| host.outer_undo),
        0,
        "Ctrl+Z reached the workspace"
    );

    host.simulate_keystroke(&primary("shift-z"));
    assert_eq!(text(&host), "wip");
}

#[test]
fn undo_in_a_read_only_field_is_still_the_fields() {
    let mut host = open(Host::single);
    host.update(|host, _, cx| {
        host.input.update(cx, |input, cx| {
            input.set_text("fixed", cx);
            input.set_read_only(true);
        })
    });
    host.simulate_input("x");
    host.simulate_keystroke(&primary("z"));
    assert_eq!(text(&host), "fixed");
    assert_eq!(host.read(|host, _| host.outer_undo), 0);
}

#[test]
fn backspace_deletes_a_whole_emoji() {
    let mut host = open(Host::single);
    host.simulate_input("a👍🏽");
    host.simulate_keystroke("backspace");
    assert_eq!(text(&host), "a");
}

#[test]
fn shift_home_selects_and_typing_replaces_the_selection() {
    let mut host = open(Host::single);
    host.simulate_input("draft");
    host.simulate_keystrokes("left shift-home");
    assert_eq!(selection(&host), 0..4);
    host.simulate_input("X");
    assert_eq!(text(&host), "Xt");
}

#[test]
fn word_keys_move_and_delete_by_word() {
    let mut host = open(Host::single);
    host.simulate_input("git");
    host.update(|host, _, cx| {
        host.input
            .update(cx, |input, cx| input.set_text("git commit amend", cx))
    });
    let word = if cfg!(target_os = "macos") {
        "alt"
    } else {
        "ctrl"
    };
    host.simulate_keystroke(&format!("{word}-backspace"));
    assert_eq!(text(&host), "git commit ");
    host.simulate_keystroke(&format!("{word}-left"));
    assert_eq!(selection(&host), 4..4);
    host.simulate_keystroke(&format!("{word}-shift-right"));
    let end = if cfg!(target_os = "macos") { 10 } else { 11 };
    assert_eq!(selection(&host), 4..end);
}

#[test]
fn enter_submits_a_single_line_field() {
    let mut host = open(Host::single);
    host.simulate_input("x");
    host.simulate_keystroke("enter");
    assert_eq!(host.read(|host, _| host.submits), 1);
    assert_eq!(text(&host), "x");
}

#[test]
fn enter_breaks_the_line_in_a_multi_line_field() {
    let mut host = open(Host::multi);
    host.simulate_input("one");
    host.simulate_keystroke("enter");
    host.simulate_input("two");
    assert_eq!(text(&host), "one\ntwo");
    assert_eq!(host.read(|host, _| host.submits), 0);
}

#[test]
fn up_and_down_keep_the_column_across_a_shorter_line() {
    let mut host = open(Host::multi);
    host.update(|host, _, cx| {
        host.input
            .update(cx, |input, cx| input.set_text("abcdef\nab\nabcdef", cx))
    });
    host.draw();
    // Caret after "abcd" on the first line.
    host.simulate_keystrokes(&format!("{} right right right right", primary("home")));
    host.simulate_keystroke("down");
    assert_eq!(
        selection(&host),
        9..9,
        "clamped to the end of the short line"
    );
    host.simulate_keystroke("down");
    assert_eq!(selection(&host), 14..14, "back to the remembered column");
    host.simulate_keystroke("up");
    host.simulate_keystroke("up");
    assert_eq!(selection(&host), 4..4);
    host.simulate_keystroke("up");
    assert_eq!(
        selection(&host),
        0..0,
        "Up on the first row goes to the start"
    );
}

#[test]
fn escape_clears_a_filter_first_and_closes_second() {
    let mut host = open(Host::single);
    host.update(|host, _, cx| {
        host.input
            .update(cx, |input, _| input.set_clear_on_escape(true))
    });
    host.simulate_input("query");
    host.simulate_keystroke("escape");
    assert_eq!(text(&host), "");
    assert_eq!(host.read(|host, _| host.outer_cancel), 0);
    host.simulate_keystroke("escape");
    assert_eq!(host.read(|host, _| host.outer_cancel), 1);
}

#[test]
fn escape_in_a_plain_field_passes_straight_on() {
    let mut host = open(Host::single);
    host.simulate_input("name");
    host.simulate_keystroke("escape");
    assert_eq!(text(&host), "name");
    assert_eq!(host.read(|host, _| host.outer_cancel), 1);
}

#[test]
fn a_multi_line_paste_into_a_single_line_field_is_flattened() {
    let mut host = open(Host::single);
    host.app()
        .write_to_clipboard(ClipboardItem::new_string("feature/login\r\n".into()));
    host.simulate_keystroke(&primary("v"));
    assert_eq!(text(&host), "feature/login");
    host.app()
        .write_to_clipboard(ClipboardItem::new_string("a\nb".into()));
    host.simulate_keystroke(&primary("v"));
    assert_eq!(text(&host), "feature/logina b");
}

#[test]
fn copy_and_cut_go_through_the_clipboard() {
    let mut host = open(Host::single);
    host.simulate_input("abc");
    host.simulate_keystrokes(&format!("{} {}", primary("a"), primary("x")));
    assert_eq!(text(&host), "");
    let copied = host
        .app()
        .read_from_clipboard()
        .and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("abc"));
}

#[test]
fn a_masked_field_never_puts_its_secret_on_the_clipboard() {
    let mut host = open(Host::single);
    host.update(|host, _, cx| host.input.update(cx, |input, _| input.set_masked(true)));
    host.app()
        .write_to_clipboard(ClipboardItem::new_string("before".into()));
    host.simulate_input("hunter2");
    host.simulate_keystrokes(&format!("{} {}", primary("a"), primary("c")));
    let clipboard = host
        .app()
        .read_from_clipboard()
        .and_then(|item| item.text());
    assert_eq!(clipboard.as_deref(), Some("before"));
}

#[test]
fn a_click_puts_the_caret_at_the_character_under_it() {
    let mut host = open(Host::single);
    host.simulate_input("e\u{301}🙂漢x");
    host.draw();
    let text = text(&host);
    for offset in [0, 3, 7, 10, text.len()] {
        let position = point_for(&host, offset);
        host.simulate_click(position, MouseButton::Left);
        assert_eq!(selection(&host), offset..offset, "click at {offset}");
    }
    let past_the_end = point_for(&host, text.len()) + point(px(80.), px(0.));
    host.simulate_click(past_the_end, MouseButton::Left);
    assert_eq!(selection(&host), text.len()..text.len());
}

#[test]
fn double_click_selects_a_word_and_shift_click_extends() {
    let mut host = open(Host::single);
    host.update(|host, _, cx| {
        host.input
            .update(cx, |input, cx| input.set_text("feat/polish pass", cx))
    });
    host.draw();
    let inside = point_for(&host, 7);
    host.simulate_event(MouseDownEvent {
        position: inside,
        button: MouseButton::Left,
        modifiers: Default::default(),
        click_count: 2,
        first_mouse: false,
    });
    host.simulate_mouse_up(inside, MouseButton::Left);
    assert_eq!(selection(&host), 5..11);

    let before = point_for(&host, 2);
    host.simulate_click(before, MouseButton::Left);
    let end = point_for(&host, 13);
    host.simulate_event(MouseDownEvent {
        position: end,
        button: MouseButton::Left,
        modifiers: gpui::Modifiers::shift(),
        click_count: 1,
        first_mouse: false,
    });
    host.simulate_mouse_up(end, MouseButton::Left);
    assert_eq!(selection(&host), 2..13);
}

#[test]
fn dragging_past_the_end_selects_to_the_end_and_scrolls() {
    let mut host = open(Host::single);
    let long = "abcdefghij".repeat(12);
    host.update(|host, _, cx| {
        host.input
            .update(cx, |input, cx| input.set_text(long.clone(), cx))
    });
    host.draw();
    host.simulate_keystroke(&primary("home"));
    host.draw();
    let start = point_for(&host, 0);
    host.simulate_mouse_down(start, MouseButton::Left);
    host.simulate_event(gpui::MouseMoveEvent {
        position: start + point(px(4000.), px(0.)),
        modifiers: Default::default(),
        pressed_button: Some(MouseButton::Left),
    });
    host.draw();
    host.simulate_mouse_up(start + point(px(4000.), px(0.)), MouseButton::Left);
    assert_eq!(selection(&host), 0..long.len());
    let scrolled = host.read(|host, cx| host.input.read(cx).scroll.x);
    assert!(
        scrolled > px(0.),
        "the field scrolled to keep the caret in view"
    );
}

#[test]
fn a_long_single_line_keeps_the_caret_in_view_while_typing() {
    let mut host = open(Host::single);
    host.simulate_input(&"word".repeat(40));
    host.draw();
    let (caret, bounds) = host.read(|host, cx| {
        let input = host.input.read(cx);
        let layout = input.layout.as_ref().unwrap();
        (
            layout.bounds.origin.x + layout.position_for(input.buffer.head(), false).x
                - layout.scroll.x,
            layout.bounds,
        )
    });
    assert!(
        caret <= bounds.right() && caret >= bounds.left(),
        "{caret:?} {bounds:?}"
    );
}

#[test]
fn the_caret_blinks_after_input_and_then_stays_solid_so_an_idle_field_stops_repainting() {
    let mut host = open(Host::single);
    host.update(|host, _, cx| host.input.update(cx, |input, cx| input.start_blink(cx)));
    let hidden = |host: &ViewTest<Host>| host.read(|host, cx| host.input.read(cx).blink.hidden);
    assert!(!hidden(&host), "solid right after input");

    host.app().advance_clock(super::BLINK_INTERVAL);
    assert!(hidden(&host), "off after one interval");
    host.app().advance_clock(super::BLINK_INTERVAL);
    assert!(!hidden(&host), "on again");

    // Typing restarts the cycle with the caret on.
    host.app().advance_clock(super::BLINK_INTERVAL);
    host.simulate_input("a");
    assert!(!hidden(&host));

    // Past the timeout the caret stays on and nothing more is scheduled: the
    // view is not notified again, so the window has no reason to redraw.
    host.app()
        .advance_clock(super::BLINK_TIMEOUT + super::BLINK_INTERVAL);
    assert!(!hidden(&host));
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    host.update(|host, _, cx| {
        let notified = notified.clone();
        cx.observe(&host.input, move |_, _, _| notified.set(notified.get() + 1))
            .detach();
    });
    host.app().advance_clock(super::BLINK_TIMEOUT * 4);
    assert_eq!(notified.get(), 0, "an idle field kept notifying");
}

#[test]
fn an_unfocused_field_stops_blinking_at_once() {
    let mut host = open(Host::single);
    host.update(|host, _, cx| host.input.update(cx, |input, cx| input.start_blink(cx)));
    host.update(|host, _, cx| host.input.update(cx, |input, cx| input.stop_blink(cx)));
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    host.update(|host, _, cx| {
        let notified = notified.clone();
        cx.observe(&host.input, move |_, _, _| notified.set(notified.get() + 1))
            .detach();
    });
    host.app().advance_clock(super::BLINK_TIMEOUT);
    assert_eq!(notified.get(), 0);
}

#[test]
fn set_text_keeps_the_first_line_of_a_value_in_a_single_line_field() {
    let mut host = open(Host::single);
    host.update(|host, _, cx| {
        host.input.update(cx, |input, cx| {
            input.set_text(
                "summary

body",
                cx,
            )
        })
    });
    assert_eq!(text(&host), "summary");
    host.simulate_keystroke(&primary("z"));
    assert_eq!(
        text(&host),
        "summary",
        "a value set by the app is not undone"
    );
}

/// Right-click the field at `offset`, and wait for the menu to be up.
fn open_menu(host: &mut ViewTest<Host>, offset: usize) {
    let position = point_for(host, offset);
    host.simulate_mouse_down(position, MouseButton::Right);
    host.simulate_mouse_up(position, MouseButton::Right);
    host.draw();
}

#[test]
fn a_right_click_opens_an_editing_menu_the_keyboard_can_work() {
    let mut host = open(Host::single);
    host.simulate_input("one two");
    host.simulate_keystroke("shift-home");
    host.draw();

    // On the selection the menu acts on it: Undo, then Cut.
    open_menu(&mut host, 3);
    assert_eq!(selection(&host), 0..7);
    host.simulate_keystroke("down");
    host.simulate_keystroke("down");
    host.simulate_keystroke("enter");
    host.draw();
    assert_eq!(text(&host), "");
    assert!(host.read(|host, cx| host.input.read(cx).menu_at.is_none()));

    // Nothing left to cut or copy: Undo, then Paste.
    open_menu(&mut host, 0);
    host.simulate_keystroke("down");
    host.simulate_keystroke("down");
    host.simulate_keystroke("enter");
    host.draw();
    assert_eq!(text(&host), "one two");
    assert_eq!(host.read(|host, _| (host.outer_undo, host.submits)), (0, 0));
}

#[test]
fn escape_closes_the_editing_menu_and_nothing_else() {
    let mut host = open(Host::single);
    host.simulate_input("text");
    open_menu(&mut host, 0);
    assert_eq!(selection(&host), 0..0, "the caret goes where the click was");
    host.simulate_input("x");
    assert_eq!(text(&host), "text", "typing does not go past the menu");
    host.simulate_keystroke("escape");
    host.draw();
    assert!(host.read(|host, cx| host.input.read(cx).menu_at.is_none()));
    assert_eq!(host.read(|host, _| host.outer_cancel), 0);
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[test]
fn a_middle_click_inserts_the_last_selection_where_it_lands() {
    let mut host = open(Host::single);
    host.simulate_input("one two");
    host.draw();
    let from = point_for(&host, 0);
    let to = point_for(&host, 3);
    host.simulate_mouse_down(from, MouseButton::Left);
    host.simulate_event(gpui::MouseMoveEvent {
        position: to,
        modifiers: Default::default(),
        pressed_button: Some(MouseButton::Left),
    });
    host.simulate_mouse_up(to, MouseButton::Left);
    assert_eq!(selection(&host), 0..3);
    host.draw();
    let end = point_for(&host, 7);
    host.simulate_mouse_down(end, MouseButton::Middle);
    host.simulate_mouse_up(end, MouseButton::Middle);
    assert_eq!(text(&host), "one twoone");
}
