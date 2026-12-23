use std::rc::{Rc, Weak};

use gpui::prelude::*;
use gpui::{
    anchored, deferred, div, px, App, ClickEvent, Context, Deferred, ElementId, Entity, Global,
    KeystrokeEvent, MouseButton, MouseDownEvent, Pixels, Point, ScrollHandle, SharedString,
    Subscription, Window,
};
use rgitui_theme::{rems_from_px, ActiveTheme, MotionDuration, StyledExt};

use crate::{
    EnterFrom, Icon, IconName, IconSize, KeyBinding, Label, LabelSize, MotionExt, Scrollbar,
};

type ItemHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type DismissHandler = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct ContextMenuItem {
    label: SharedString,
    detail: Option<SharedString>,
    icon: Option<IconName>,
    destructive: bool,
    disabled: bool,
    is_separator: bool,
    shortcut: Option<SharedString>,
    on_click: Option<ItemHandler>,
}

impl ContextMenuItem {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            detail: None,
            icon: None,
            destructive: false,
            disabled: false,
            is_separator: false,
            shortcut: None,
            on_click: None,
        }
    }

    pub fn separator() -> Self {
        Self {
            label: "".into(),
            detail: None,
            icon: None,
            destructive: false,
            disabled: false,
            is_separator: true,
            shortcut: None,
            on_click: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// What the entry does, in a few muted words after its label.
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// A leading icon.
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Draws the entry in the error colour: it discards or rewrites work.
    pub fn destructive(mut self, destructive: bool) -> Self {
        self.destructive = destructive;
        self
    }

    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

/// How close to the window's edges a menu may come.
const WINDOW_MARGIN: f32 = 8.;

/// A menu of actions, opened by a right click with [`ContextMenu::open_at`].
///
/// While it is on screen it takes the keyboard: Up and Down move the
/// highlight, Enter runs the highlighted entry and Escape closes it. Focus
/// stays where it was, so closing the menu leaves the user in the same place.
#[derive(IntoElement)]
pub struct ContextMenu {
    items: Vec<ContextMenuItem>,
    min_width: f32,
    on_dismiss: Option<DismissHandler>,
}

impl Default for ContextMenu {
    fn default() -> Self {
        Self::new()
    }
}

impl ContextMenu {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            min_width: 180.0,
            on_dismiss: None,
        }
    }

    pub fn item(mut self, item: ContextMenuItem) -> Self {
        self.items.push(item);
        self
    }

    pub fn separator(mut self) -> Self {
        self.items.push(ContextMenuItem::separator());
        self
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    /// The menu over the window at `position`, where it was asked for, kept
    /// inside the window. `on_dismiss` runs on Escape and on a press anywhere
    /// else; the owner stops drawing the menu then, and when an entry runs.
    pub fn open_at(
        mut self,
        position: Point<Pixels>,
        on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Deferred {
        let on_dismiss: DismissHandler = Rc::new(on_dismiss);
        self.on_dismiss = Some(on_dismiss.clone());
        // Named by where it is, so a menu opened elsewhere while this one is
        // up starts afresh rather than with this one's highlight.
        let id = ElementId::from(SharedString::from(format!("context-menu-{position:?}")));
        deferred(
            anchored()
                .position(position)
                .snap_to_window_with_margin(px(WINDOW_MARGIN))
                .child(
                    div()
                        .id(id)
                        .occlude()
                        .on_mouse_down_out(move |_: &MouseDownEvent, window, cx| {
                            on_dismiss(window, cx)
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(self),
                ),
        )
        .with_priority(1)
    }
}

/// Set while a menu is on screen, so tooltips stay out of its way. Holds the
/// menu's own token rather than a flag: it needs no clearing, however the
/// menu goes away.
struct OpenMenu(Weak<()>);

impl Global for OpenMenu {}

/// Whether any context menu is on screen.
pub(crate) fn a_menu_is_open(cx: &App) -> bool {
    cx.try_global::<OpenMenu>()
        .is_some_and(|menu| menu.0.strong_count() > 0)
}

/// What an open menu remembers between frames.
struct MenuState {
    /// The handler of each entry, `None` for one that cannot be chosen.
    actions: Vec<Option<ItemHandler>>,
    on_dismiss: Option<DismissHandler>,
    highlighted: Option<usize>,
    scroll: ScrollHandle,
    _open: Rc<()>,
    _keys: Subscription,
}

/// What a key pressed over an open menu does.
#[derive(Debug, PartialEq, Eq)]
enum MenuKey {
    Highlight(Option<usize>),
    Activate,
    Dismiss,
    /// Swallowed: a letter meant for the menu must not reach a shortcut of
    /// the panel behind it.
    Ignore,
}

/// What `key` does to a menu whose entries can be chosen where `enabled` says
/// so. Moving wraps at both ends and passes over the other entries.
fn menu_key(key: &str, enabled: &[bool], highlighted: Option<usize>) -> MenuKey {
    let first = || enabled.iter().position(|enabled| *enabled);
    let last = || enabled.iter().rposition(|enabled| *enabled);
    match key {
        "down" => {
            let next = highlighted
                .and_then(|from| (from + 1..enabled.len()).find(|index| enabled[*index]));
            MenuKey::Highlight(next.or_else(first))
        }
        "up" => {
            let previous =
                highlighted.and_then(|from| (0..from).rev().find(|index| enabled[*index]));
            MenuKey::Highlight(previous.or_else(last))
        }
        "home" | "pageup" => MenuKey::Highlight(first()),
        "end" | "pagedown" => MenuKey::Highlight(last()),
        "enter" | "space" => MenuKey::Activate,
        "escape" => MenuKey::Dismiss,
        _ => MenuKey::Ignore,
    }
}

impl MenuState {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let open = Rc::new(());
        cx.set_global(OpenMenu(Rc::downgrade(&open)));
        // Before the key bindings, which would otherwise take the arrows for
        // the list the menu was opened on.
        let menu = cx.weak_entity();
        let owner = window.window_handle();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() == owner {
                if let Some(menu) = menu.upgrade() {
                    Self::on_key(&menu, event, window, cx);
                }
            }
        });
        Self {
            actions: Vec::new(),
            on_dismiss: None,
            highlighted: None,
            scroll: ScrollHandle::new(),
            _open: open,
            _keys: keys,
        }
    }

    fn on_key(menu: &Entity<Self>, event: &KeystrokeEvent, window: &mut Window, cx: &mut App) {
        let (enabled, highlighted, dismiss) = {
            let state = menu.read(cx);
            let enabled: Vec<bool> = state.actions.iter().map(Option::is_some).collect();
            (enabled, state.highlighted, state.on_dismiss.clone())
        };
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            // A shortcut goes where it always does, without the menu.
            if let Some(dismiss) = dismiss {
                dismiss(window, cx);
            }
            return;
        }
        cx.stop_propagation();
        match menu_key(&event.keystroke.key, &enabled, highlighted) {
            MenuKey::Highlight(index) => menu.update(cx, |state, cx| {
                state.highlighted = index;
                if let Some(index) = index {
                    state.scroll.scroll_to_item(index);
                }
                cx.notify();
            }),
            MenuKey::Activate => {
                let action = highlighted.and_then(|index| menu.read(cx).actions[index].clone());
                if let Some(action) = action {
                    action(&ClickEvent::default(), window, cx);
                }
            }
            MenuKey::Dismiss => {
                if let Some(dismiss) = dismiss {
                    dismiss(window, cx);
                }
            }
            MenuKey::Ignore => {}
        }
    }
}

impl RenderOnce for ContextMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state("context-menu-state", cx, MenuState::new);
        let actions = self
            .items
            .iter()
            .map(|item| item.on_click.clone().filter(|_| !item.disabled))
            .collect();
        let (highlighted, scroll) = state.update(cx, |state, _| {
            state.actions = actions;
            state.on_dismiss = self.on_dismiss;
            (state.highlighted, state.scroll.clone())
        });

        let colors = cx.colors();
        let highlight_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        // Dividers in a popover use the full border colour: the variant is
        // tuned for panels and can match the popover's own surface.
        let separator = colors.border;
        let max_height = window.viewport_size().height - px(WINDOW_MARGIN * 2.);

        // Rows sit inset 4px inside the menu's edge, Zed-style, so their
        // rounded hover background never touches the menu border.
        let mut rows = div()
            .id("context-menu-rows")
            .v_flex()
            .p_1()
            .max_h(max_height)
            .overflow_y_scroll()
            .track_scroll(&scroll);

        for (i, item) in self.items.into_iter().enumerate() {
            if item.is_separator {
                rows = rows.child(div().flex_none().mx_neg_1().my_1().h(px(1.)).bg(separator));
                continue;
            }

            let disabled = item.disabled;
            let mut row = div()
                .id(ElementId::NamedInteger("ctx-item".into(), i as u64))
                .h_flex()
                .flex_none()
                .w_full()
                .h(rems_from_px(26.))
                .px_2()
                .gap_2()
                .rounded_medium();

            if disabled {
                row = row.cursor_not_allowed();
            } else {
                // One highlight, moved by the pointer and the arrow keys alike.
                let hovered = state.clone();
                row = row
                    .when(highlighted == Some(i), |row| row.bg(highlight_bg))
                    .active(move |s| s.bg(active_bg))
                    .cursor_pointer()
                    .on_hover(move |inside, _, cx| {
                        hovered.update(cx, |state, cx| {
                            if *inside {
                                state.highlighted = Some(i);
                            } else if state.highlighted == Some(i) {
                                state.highlighted = None;
                            }
                            cx.notify();
                        });
                    });
                if let Some(on_click) = item.on_click {
                    row = row.on_click(move |event, window, cx| on_click(event, window, cx));
                }
            }

            let (text_color, icon_color) = if disabled {
                (crate::Color::Disabled, crate::Color::Disabled)
            } else if item.destructive {
                (crate::Color::Error, crate::Color::Error)
            } else {
                (crate::Color::Default, crate::Color::Muted)
            };

            if let Some(icon) = item.icon {
                row = row.child(Icon::new(icon).size(IconSize::XSmall).color(icon_color));
            }

            row = row.child(
                div().flex_1().min_w_0().child(
                    Label::new(item.label)
                        .size(LabelSize::Small)
                        .color(text_color)
                        .truncate(),
                ),
            );

            if let Some(detail) = item.detail {
                row = row.child(
                    div().pl_4().flex_shrink_0().child(
                        Label::new(detail)
                            .size(LabelSize::XSmall)
                            .color(if disabled {
                                crate::Color::Disabled
                            } else {
                                crate::Color::Muted
                            }),
                    ),
                );
            }

            if let Some(shortcut) = item.shortcut {
                row = row.child(
                    div()
                        .pl_4()
                        .child(KeyBinding::new(shortcut).color(if disabled {
                            crate::Color::Disabled
                        } else {
                            crate::Color::Muted
                        })),
                );
            }

            rows = rows.child(row);
        }

        div()
            .min_w(px(self.min_width))
            .elevation_2(cx)
            .child(rows)
            .child(Scrollbar::vertical("context-menu-scrollbar", scroll).overlay())
            .enter_from_with(
                "context-menu-entrance",
                EnterFrom::Above,
                MotionDuration::Fast,
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, FocusHandle, Render};
    use rgitui_test_support::ViewTest;

    #[test]
    fn the_arrows_wrap_and_pass_over_what_cannot_be_chosen() {
        let enabled = [false, true, false, true, true, false];
        let press = |key, from| menu_key(key, &enabled, from);
        assert_eq!(press("down", None), MenuKey::Highlight(Some(1)));
        assert_eq!(press("down", Some(1)), MenuKey::Highlight(Some(3)));
        assert_eq!(press("down", Some(4)), MenuKey::Highlight(Some(1)));
        assert_eq!(press("up", None), MenuKey::Highlight(Some(4)));
        assert_eq!(press("up", Some(1)), MenuKey::Highlight(Some(4)));
        assert_eq!(press("home", Some(4)), MenuKey::Highlight(Some(1)));
        assert_eq!(press("end", None), MenuKey::Highlight(Some(4)));
        assert_eq!(menu_key("down", &[false], None), MenuKey::Highlight(None));
        assert_eq!(press("s", Some(1)), MenuKey::Ignore);
    }

    struct Host {
        focus: FocusHandle,
        open: bool,
        chosen: Vec<&'static str>,
        keys: usize,
    }

    impl Host {
        fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Self {
                focus,
                open: true,
                chosen: Vec::new(),
                keys: 0,
            }
        }
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let host = cx.weak_entity();
            let item = |name: &'static str| {
                let host = host.clone();
                ContextMenuItem::new(name).on_click(move |_, _, cx| {
                    host.update(cx, |host, cx| {
                        host.chosen.push(name);
                        host.open = false;
                        cx.notify();
                    })
                    .ok();
                })
            };
            let menu = ContextMenu::new()
                .item(item("first").disabled(true))
                .item(item("second"))
                .separator()
                .item(item("third"));
            let dismissed = host.clone();
            div()
                .size_full()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|host, _, _, _| host.keys += 1))
                .when(self.open, |el| {
                    el.child(menu.open_at(point(px(20.), px(20.)), move |_, cx| {
                        dismissed
                            .update(cx, |host, cx| {
                                host.open = false;
                                cx.notify();
                            })
                            .ok();
                    }))
                })
        }
    }

    #[test]
    fn the_keyboard_works_the_menu_and_leaves_focus_alone() {
        let mut host = ViewTest::open(Host::new);
        host.draw();
        host.update(|_, _, cx| assert!(a_menu_is_open(cx)));
        host.simulate_keystroke("down");
        host.draw();
        host.simulate_keystroke("down");
        host.draw();
        host.simulate_keystroke("enter");
        host.draw();
        host.draw();
        host.update(|host, window, cx| {
            assert_eq!(host.chosen, ["third"]);
            assert_eq!(host.keys, 0, "the panel behind saw none of it");
            assert!(host.focus.is_focused(window));
            assert!(!a_menu_is_open(cx));
        });

        host.update(|host, _, cx| {
            host.open = true;
            cx.notify();
        });
        host.draw();
        host.simulate_keystroke("escape");
        host.draw();
        host.simulate_keystroke("x");
        host.update(|host, _, _| {
            assert!(!host.open);
            assert_eq!(host.chosen, ["third"]);
            assert_eq!(host.keys, 1, "keys go back to the panel");
        });
    }
}
