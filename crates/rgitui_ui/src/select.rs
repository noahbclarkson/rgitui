//! A dropdown select.
//!
//! The component library had no Select, no Combobox and no searchable picker,
//! so every closed choice in settings was rendered as a row of pills — which
//! is why a four-item model list overflowed the default window.
//!
//! State (open/closed, highlighted row) is owned here, because a stateless
//! popover cannot support keyboard navigation, and the settings page had no
//! keyboard support at all.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    anchored, canvas, deferred, div, point, px, Anchor, App, Bounds, ClickEvent, Context,
    ElementId, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent,
    Pixels, Render, ScrollHandle, SharedString, StyleRefinement, Subscription, Window,
};
use rgitui_theme::{rems_from_px, ActiveTheme, Color, MotionDuration, Radius, StyledExt};

use crate::{EnterFrom, Icon, IconName, IconSize, Label, LabelSize, MotionExt, Scrollbar};

/// How long typed letters keep building one type-ahead prefix.
const TYPE_AHEAD_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectOption {
    pub id: SharedString,
    pub label: SharedString,
    /// Second line, rendered muted.
    pub detail: Option<SharedString>,
    pub icon: Option<IconName>,
    pub disabled: bool,
}

impl SelectOption {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            detail: None,
            icon: None,
            disabled: false,
        }
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

#[derive(Debug, Clone)]
pub enum SelectEvent {
    Changed(SharedString),
    Dismissed,
}

/// Move a highlight by `delta`, skipping disabled rows so Enter can never
/// commit one, and clamping at both ends rather than wrapping.
///
/// Pure, so the whole keyboard-navigation contract is testable without a
/// display.
pub fn next_enabled_option(options: &[SelectOption], from: usize, delta: isize) -> usize {
    if options.is_empty() {
        return 0;
    }
    let len = options.len() as isize;
    let mut index = from as isize;
    for _ in 0..len {
        index = (index + delta).clamp(0, len - 1);
        if !options[index as usize].disabled {
            return index as usize;
        }
        // Every remaining candidate in this direction is disabled.
        if index == 0 || index == len - 1 {
            break;
        }
    }
    from.min(options.len().saturating_sub(1))
}

/// The option typing `prefix` leads to, ignoring case: the first enabled
/// option whose label starts with it, searching from `from` and wrapping.
/// Pressing the same letter again moves on to the next option with that
/// initial, as in a native list, so "g g g" walks every "G…" option.
pub fn type_ahead_match(options: &[SelectOption], prefix: &str, from: usize) -> Option<usize> {
    let prefix = prefix.to_lowercase();
    let mut chars = prefix.chars();
    let first = chars.next()?;
    let repeated = chars.all(|c| c == first);
    let (needle, start) = if repeated {
        (first.to_string(), from + 1)
    } else {
        (prefix.clone(), from)
    };
    let len = options.len();
    (0..len)
        .map(|step| (start + step) % len.max(1))
        .find(|&index| {
            let option = &options[index];
            !option.disabled && option.label.to_lowercase().starts_with(&needle)
        })
}

pub struct Select {
    id: ElementId,
    options: Vec<SelectOption>,
    selected: Option<SharedString>,
    placeholder: Option<SharedString>,
    open: bool,
    highlighted: usize,
    full_width: bool,
    disabled: bool,
    tab_index: isize,
    focus_handle: FocusHandle,
    /// Where the trigger was last painted, so the menu can attach to it and
    /// open above it when there is no room below.
    trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    menu_scroll: ScrollHandle,
    type_ahead: String,
    type_ahead_at: Option<Instant>,
    /// Held while the menu is open; see [`Self::take_escape`].
    escape: Option<Subscription>,
}

impl EventEmitter<SelectEvent> for Select {}

impl Focusable for Select {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Select {
    pub fn new(id: impl Into<ElementId>, cx: &mut Context<Self>) -> Self {
        Self {
            id: id.into(),
            options: Vec::new(),
            selected: None,
            placeholder: None,
            open: false,
            highlighted: 0,
            full_width: false,
            disabled: false,
            tab_index: 0,
            focus_handle: cx.focus_handle(),
            trigger_bounds: Rc::new(Cell::new(Bounds::default())),
            menu_scroll: ScrollHandle::new(),
            type_ahead: String::new(),
            type_ahead_at: None,
            escape: None,
        }
    }

    pub fn set_options(&mut self, options: Vec<SelectOption>, cx: &mut Context<Self>) {
        self.options = options;
        self.highlighted = self.selected_index().unwrap_or(0);
        cx.notify();
    }

    pub fn set_selected(&mut self, id: Option<SharedString>, cx: &mut Context<Self>) {
        self.selected = id;
        self.highlighted = self.selected_index().unwrap_or(0);
        cx.notify();
    }

    pub fn set_placeholder(
        &mut self,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.placeholder = Some(placeholder.into());
        cx.notify();
    }

    pub fn set_full_width(&mut self, full_width: bool, cx: &mut Context<Self>) {
        self.full_width = full_width;
        cx.notify();
    }

    pub fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        self.disabled = disabled;
        if disabled {
            self.open = false;
            self.escape = None;
        }
        cx.notify();
    }

    pub fn set_tab_index(&mut self, tab_index: isize, cx: &mut Context<Self>) {
        self.tab_index = tab_index;
        cx.notify();
    }

    pub fn selected(&self) -> Option<&SharedString> {
        self.selected.as_ref()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.options
            .iter()
            .position(|option| &option.id == selected)
    }

    /// The text shown on the closed trigger.
    fn trigger_label(&self) -> SharedString {
        // A selection that is no longer in the option list still shows its raw
        // id rather than reverting to the placeholder: a pinned model that has
        // left the catalogue must stay visible and changeable.
        match self.selected_index() {
            Some(index) => self.options[index].label.clone(),
            None => self
                .selected
                .clone()
                .filter(|selected| !selected.is_empty())
                .or_else(|| self.placeholder.clone())
                .unwrap_or_else(|| rgitui_i18n::t!("select.placeholder")),
        }
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        self.open = !self.open;
        if self.open {
            self.highlighted = self.selected_index().unwrap_or(0);
            self.menu_scroll.scroll_to_item(self.highlighted);
            self.take_escape(cx);
        } else {
            self.escape = None;
            cx.emit(SelectEvent::Dismissed);
        }
        cx.notify();
    }

    /// Has the next Escape close the menu. The window around it usually binds
    /// Escape to its own Cancel, and gpui runs a binding before any key
    /// listener, so without this Escape would close that window instead.
    fn take_escape(&mut self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        self.escape = Some(cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key != "escape" {
                return;
            }
            this.update(cx, |this, cx| {
                if this.open && this.focus_handle.is_focused(window) {
                    this.close(cx);
                    cx.stop_propagation();
                }
            })
            .ok();
        }));
    }

    /// Close the menu, emitting `Dismissed` if it was open.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.escape = None;
        cx.emit(SelectEvent::Dismissed);
        cx.notify();
    }

    fn commit(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(option) = self.options.get(index) else {
            return;
        };
        if option.disabled {
            return;
        }
        let id = option.id.clone();
        self.selected = Some(id.clone());
        self.open = false;
        self.escape = None;
        cx.emit(SelectEvent::Changed(id));
        cx.notify();
    }

    /// Moves the highlight to `index` and scrolls the menu to it.
    fn highlight(&mut self, index: usize, cx: &mut Context<Self>) {
        self.highlighted = index;
        self.menu_scroll.scroll_to_item(index);
        cx.notify();
    }

    /// A typed letter: the next option starting with what has been typed in
    /// the last second. Open, it moves the highlight; closed, it picks the
    /// option, as a native dropdown does.
    fn type_ahead(&mut self, typed: &str, cx: &mut Context<Self>) -> bool {
        let now = Instant::now();
        if self
            .type_ahead_at
            .is_none_or(|at| now.duration_since(at) > TYPE_AHEAD_TIMEOUT)
        {
            self.type_ahead.clear();
        }
        self.type_ahead_at = Some(now);
        self.type_ahead.push_str(typed);
        let from = if self.open {
            self.highlighted
        } else {
            self.selected_index().unwrap_or(0)
        };
        let Some(index) = type_ahead_match(&self.options, &self.type_ahead, from) else {
            return false;
        };
        if self.open {
            self.highlight(index, cx);
        } else if Some(index) != self.selected_index() {
            self.commit(index, cx);
        }
        true
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let modifiers = keystroke.modifiers;
        if let Some(typed) = keystroke.key_char.as_deref() {
            let plain = !modifiers.control && !modifiers.alt && !modifiers.platform;
            if plain && key != "space" && !self.disabled && self.type_ahead(typed, cx) {
                cx.stop_propagation();
                return;
            }
        }
        if !self.open {
            if matches!(key, "enter" | "space" | "down" | "up") {
                self.toggle(cx);
                cx.stop_propagation();
            }
            return;
        }

        match key {
            // Tab closes the menu and lets focus move on.
            "tab" => {
                self.close(cx);
                return;
            }
            "enter" => {
                let index = self.highlighted;
                self.commit(index, cx);
            }
            "down" => {
                let next = next_enabled_option(&self.options, self.highlighted, 1);
                self.highlight(next, cx);
            }
            "up" => {
                let next = next_enabled_option(&self.options, self.highlighted, -1);
                self.highlight(next, cx);
            }
            "home" | "pageup" => {
                let first = if self.options.first().is_some_and(|o| o.disabled) {
                    next_enabled_option(&self.options, 0, 1)
                } else {
                    0
                };
                self.highlight(first, cx);
            }
            "end" | "pagedown" => {
                let last = self.options.len().saturating_sub(1);
                let last = if self.options.get(last).is_some_and(|o| o.disabled) {
                    next_enabled_option(&self.options, last, -1)
                } else {
                    last
                };
                self.highlight(last, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for Select {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let label = self.trigger_label();
        let is_placeholder = self.selected.is_none();

        let trigger_bounds = self.trigger_bounds.clone();
        let mut trigger = div()
            .id(self.id.clone())
            .track_focus(&self.focus_handle)
            .tab_index(self.tab_index)
            // Not `h_flex()`: this row owns its own alignment and the forced
            // vertical centring interferes once a detail line is present.
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            // Same height, padding and radius as `TextInput`, so a select and
            // a text field side by side in a form line up.
            .h(rems_from_px(32.))
            .px(px(10.))
            .rounded(Radius::SMALL)
            .border_1()
            .border_color(colors.border)
            .bg(if self.disabled {
                colors.element_disabled
            } else {
                colors.editor_background
            })
            .focus_visible({
                let focused = colors.border_focused;
                move |style: StyleRefinement| style.border_color(focused)
            })
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(label)
                        .size(LabelSize::Small)
                        .color(if self.disabled {
                            Color::Disabled
                        } else if is_placeholder {
                            Color::Muted
                        } else {
                            Color::Default
                        })
                        .truncate(),
                ),
            )
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                canvas(
                    move |bounds, _, _| trigger_bounds.set(bounds),
                    |_, _, _, _| {},
                )
                // Pinned to the corner: unpinned, it starts where the row's
                // next child would, inside the padding.
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            );

        if self.full_width {
            trigger = trigger.w_full();
        } else {
            trigger = trigger.min_w(px(180.));
        }

        if !self.disabled {
            trigger = trigger
                .cursor_pointer()
                // A hovered select must not look focused; see `TextInput`.
                .hover(|style| style.border_color(colors.border_focused.opacity(0.5)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.toggle(cx);
                }));
        }

        let mut container = div().relative().child(trigger);
        if self.full_width {
            container = container.w_full();
        }

        if !self.open {
            return container;
        }

        let trigger = self.trigger_bounds.get();
        let mut menu = div()
            .id("select-menu")
            .flex()
            .flex_col()
            .min_w(trigger.size.width.max(px(200.)))
            .max_h(px(280.))
            .overflow_y_scroll()
            .track_scroll(&self.menu_scroll)
            .p_1()
            .elevation_2(cx)
            // A press anywhere else closes the menu. A press on the trigger is
            // left to the trigger, whose click toggles it shut.
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if event.button == MouseButton::Left && !trigger.contains(&event.position) {
                    this.close(cx);
                }
            }));

        for (index, option) in self.options.iter().enumerate() {
            let is_selected = self.selected.as_ref() == Some(&option.id);
            let is_highlighted = index == self.highlighted;
            let disabled = option.disabled;

            let mut row = div()
                .id(ElementId::NamedInteger(
                    "select-option".into(),
                    index as u64,
                ))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .py(px(4.))
                .rounded_medium()
                .when(is_highlighted && !disabled, |el| {
                    el.bg(colors.ghost_element_selected)
                })
                .when_some(option.icon, |el, icon| {
                    el.child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Label::new(option.label.clone())
                                .size(LabelSize::Small)
                                .color(if disabled {
                                    Color::Disabled
                                } else {
                                    Color::Default
                                }),
                        )
                        .when_some(option.detail.clone(), |el, detail| {
                            el.child(
                                Label::new(detail)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        }),
                )
                .when(is_selected, |el| {
                    el.child(
                        Icon::new(IconName::Check)
                            .size(IconSize::XSmall)
                            .color(Color::Accent),
                    )
                });

            if !disabled {
                // The highlighted row keeps its background under the pointer.
                if !is_highlighted {
                    row = row.hover(|style| style.bg(colors.ghost_element_hover));
                }
                row = row.cursor_pointer().on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.commit(index, cx);
                    },
                ));
            }

            menu = menu.child(row);
        }
        let menu = menu.child(
            Scrollbar::vertical("select-menu-scrollbar", self.menu_scroll.clone()).overlay(),
        );

        // Attached to the trigger rather than offset inside it, so gpui knows
        // the menu's real size and opens it above the trigger when the window
        // has no room below.
        container.child(deferred(
            anchored()
                .attach(trigger, Anchor::BottomLeft)
                .anchor(Anchor::TopLeft)
                .offset(point(px(0.), px(4.)))
                .snap_to_window_with_margin(px(8.))
                .child(menu.enter_from_with(
                    "select-menu-entrance",
                    EnterFrom::Above,
                    MotionDuration::Fast,
                )),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(specs: &[(&str, bool)]) -> Vec<SelectOption> {
        specs
            .iter()
            .map(|(id, disabled)| SelectOption::new(*id, *id).disabled(*disabled))
            .collect()
    }

    fn nav(specs: &[(&str, bool)], from: usize, delta: isize) -> usize {
        next_enabled_option(&options(specs), from, delta)
    }

    #[test]
    fn arrow_navigation_moves_one_row_at_a_time() {
        let specs = [("a", false), ("b", false), ("c", false)];
        assert_eq!(nav(&specs, 0, 1), 1);
        assert_eq!(nav(&specs, 1, 1), 2);
        assert_eq!(nav(&specs, 2, -1), 1);
    }

    #[test]
    fn navigation_clamps_at_both_ends_rather_than_wrapping() {
        let specs = [("a", false), ("b", false)];
        assert_eq!(nav(&specs, 1, 1), 1);
        assert_eq!(nav(&specs, 0, -1), 0);
    }

    /// Enter must never commit a disabled row, so the highlight skips them.
    #[test]
    fn navigation_skips_disabled_rows() {
        let specs = [("a", false), ("b", true), ("c", false)];
        assert_eq!(nav(&specs, 0, 1), 2);
        assert_eq!(nav(&specs, 2, -1), 0);
    }

    #[test]
    fn navigation_on_an_empty_list_stays_put_instead_of_panicking() {
        assert_eq!(nav(&[], 0, 1), 0);
        assert_eq!(nav(&[], 0, -1), 0);
    }

    #[test]
    fn a_run_of_disabled_rows_at_the_edge_leaves_the_highlight_where_it_was() {
        let specs = [("a", false), ("b", true), ("c", true)];
        assert_eq!(nav(&specs, 0, 1), 0);
    }

    #[test]
    fn typing_jumps_to_the_first_option_with_that_prefix() {
        let options = options(&[
            ("Never", false),
            ("Every 5 minutes", false),
            ("Every 15 minutes", false),
            ("Hourly", false),
        ]);
        assert_eq!(type_ahead_match(&options, "h", 0), Some(3));
        assert_eq!(type_ahead_match(&options, "every 1", 0), Some(2));
        assert_eq!(
            type_ahead_match(&options, "EVERY 5", 3),
            Some(1),
            "wraps, ignores case"
        );
        assert_eq!(type_ahead_match(&options, "x", 0), None);
        assert_eq!(type_ahead_match(&[], "a", 0), None);
    }

    #[test]
    fn the_same_letter_again_cycles_through_its_options_and_skips_disabled_ones() {
        let options = options(&[
            ("Every 5", false),
            ("Never", false),
            ("Every 15", true),
            ("Each", false),
        ]);
        assert_eq!(type_ahead_match(&options, "e", 0), Some(3));
        assert_eq!(type_ahead_match(&options, "ee", 3), Some(0));
    }

    #[test]
    fn option_builders_compose() {
        let option = SelectOption::new("id", "Label")
            .detail("1M ctx")
            .icon(IconName::Sparkle)
            .disabled(true);
        assert_eq!(option.id, "id");
        assert_eq!(option.detail.as_deref(), Some("1M ctx"));
        assert_eq!(option.icon, Some(IconName::Sparkle));
        assert!(option.disabled);
    }

    mod headless {
        use gpui::Entity;
        use rgitui_test_support::ViewTest;

        use super::*;

        struct Host {
            select: Entity<Select>,
            dismissed: usize,
            window_closed: usize,
        }

        impl Host {
            fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
                let select = cx.new(|cx| {
                    let mut select = Select::new("select", cx);
                    select.set_options(options(&[("a", false), ("b", false)]), cx);
                    select
                });
                cx.subscribe(&select, |host: &mut Self, _, event: &SelectEvent, _| {
                    if let SelectEvent::Dismissed = event {
                        host.dismissed += 1;
                    }
                })
                .detach();
                Self {
                    select,
                    dismissed: 0,
                    window_closed: 0,
                }
            }
        }

        impl Render for Host {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .on_action(cx.listener(|host, _: &CloseWindow, _, _| host.window_closed += 1))
                    .child(self.select.clone())
            }
        }

        gpui::actions!(select_test, [CloseWindow]);

        /// The settings window binds Escape to closing itself.
        #[test]
        fn escape_closes_an_open_menu_and_leaves_the_window_alone() {
            let mut view = ViewTest::open(Host::new);
            view.update(|host, window, cx| {
                cx.bind_keys([gpui::KeyBinding::new("escape", CloseWindow, None)]);
                let focus = host.select.read(cx).focus_handle.clone();
                focus.focus(window, cx);
                host.select.update(cx, |select, cx| select.toggle(cx));
            });
            view.draw();
            view.simulate_keystroke("escape");
            view.read(|host, cx| {
                assert!(!host.select.read(cx).is_open());
                assert_eq!((host.dismissed, host.window_closed), (1, 0));
            });
            view.draw();
            view.simulate_keystroke("escape");
            view.read(|host, _| assert_eq!((host.dismissed, host.window_closed), (1, 1)));
        }

        #[test]
        fn close_dismisses_an_open_menu_once_and_leaves_a_closed_one_alone() {
            let mut view = ViewTest::open(Host::new);
            view.update(|host, _, cx| {
                host.select.update(cx, |select, cx| {
                    select.toggle(cx);
                    select.close(cx);
                    select.close(cx);
                });
            });
            view.read(|host, cx| {
                assert!(!host.select.read(cx).is_open());
                assert_eq!(host.dismissed, 1);
            });
        }
    }
}
