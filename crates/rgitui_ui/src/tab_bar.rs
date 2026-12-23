use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, App, ClickEvent, CursorStyle, ElementId, MouseButton, MouseDownEvent,
    ScrollHandle, SharedString, Window,
};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use smallvec::SmallVec;

use crate::{IconButton, IconName, Label, LabelSize, Scrollbar};

type MouseDownHandler = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App)>;

/// A single tab in a tab bar.
#[derive(IntoElement)]
pub struct Tab {
    id: ElementId,
    label: SharedString,
    active: bool,
    dirty: bool,
    unseen: bool,
    closeable: bool,
    tooltip: Option<SharedString>,
    on_click: Option<crate::ClickHandler>,
    on_secondary_click: Option<MouseDownHandler>,
    on_close: Option<crate::ClickHandler>,
}

impl Tab {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            active: false,
            dirty: false,
            unseen: false,
            closeable: true,
            tooltip: None,
            on_click: None,
            on_secondary_click: None,
            on_close: None,
        }
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub fn dirty(mut self, dirty: bool) -> Self {
        self.dirty = dirty;
        self
    }

    /// Something in the tab changed since the user last looked at it, such
    /// as a worktree an agent is working in.
    pub fn unseen(mut self, unseen: bool) -> Self {
        self.unseen = unseen;
        self
    }

    pub fn closeable(mut self, closeable: bool) -> Self {
        self.closeable = closeable;
        self
    }

    /// Text shown when the pointer rests on the tab, e.g. the full path behind
    /// a tab labelled with only a folder name.
    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// What a right click on the tab does.
    pub fn on_secondary_click(
        mut self,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_secondary_click = Some(Box::new(handler));
        self
    }

    pub fn on_close(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_close = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Tab {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let bg = if self.active {
            colors.tab_active_background
        } else {
            colors.tab_inactive_background
        };

        let label_color = if self.active {
            Color::Default
        } else {
            Color::Muted
        };

        let active_bg = colors.ghost_element_active;

        let mut tab = div()
            .id(self.id.clone())
            .group("tab")
            .h_flex()
            // Fill the bar so the active underline sits on the bar's bottom
            // edge instead of floating a pixel above it.
            .h_full()
            // A tab keeps its width when there are more than fit; the bar
            // scrolls instead.
            .flex_shrink_0()
            .max_w(rgitui_theme::rems_from_px(220.))
            .px_2()
            .gap_1()
            .bg(bg)
            .cursor(CursorStyle::PointingHand)
            .active(move |s| s.bg(active_bg));

        // Only inactive tabs take the hover background: on the active tab it
        // would replace the background that marks it as active.
        if !self.active {
            tab = tab.hover(|s| s.bg(colors.ghost_element_hover));
        }

        // The underline is always laid out, transparent on inactive tabs, so
        // the label does not jump up a pixel when its tab becomes active.
        tab = tab.border_b_2().border_color(if self.active {
            colors.text_accent
        } else {
            colors.border_transparent
        });

        if let Some(on_click) = self.on_click {
            tab = tab.on_click(on_click);
        }

        if let Some(on_secondary_click) = self.on_secondary_click {
            tab = tab.on_mouse_down(MouseButton::Right, on_secondary_click);
        }

        let on_close = self.on_close.map(std::rc::Rc::new);
        if let Some(on_close) = on_close.clone().filter(|_| self.closeable) {
            tab = tab.on_aux_click(move |event, window, cx| {
                if event.is_middle_click() {
                    on_close(event, window, cx);
                }
            });
        }

        if let Some(tooltip) = self.tooltip {
            tab = tab.tooltip(crate::Tooltip::text(tooltip));
        }

        // Dirty indicator
        if self.dirty {
            tab = tab.child(
                div()
                    .flex_shrink_0()
                    .w(px(6.))
                    .h(px(6.))
                    .rounded_full()
                    .bg(colors.text_accent),
            );
        }

        tab = tab.child(
            div().min_w_0().child(
                Label::new(self.label)
                    .size(LabelSize::Small)
                    .color(label_color)
                    .truncate(),
            ),
        );

        if self.unseen {
            tab = tab.child(
                div()
                    .flex_shrink_0()
                    .w(px(6.))
                    .h(px(6.))
                    .rounded_full()
                    .bg(cx.status().info),
            );
        }

        // Close button (visible on hover or when active)
        if self.closeable {
            let is_active = self.active;
            let mut close_btn = IconButton::new(
                ElementId::Name(format!("{}-close", self.id).into()),
                IconName::X,
            )
            .size(crate::ButtonSize::Compact)
            .color(Color::Muted)
            .tooltip(rgitui_i18n::t!("common.close"));

            if let Some(on_close) = on_close {
                close_btn = close_btn.on_click(move |event, window, cx| {
                    // Prevent the click from bubbling to the tab row, which would
                    // otherwise activate the tab on the same gesture that closes it.
                    cx.stop_propagation();
                    on_close(event, window, cx);
                });
            }

            // Only show close button on hover or when tab is active
            tab = tab.child(
                div()
                    .flex_shrink_0()
                    .when(!is_active, |el| {
                        el.invisible().group_hover("tab", |s| s.visible())
                    })
                    .child(close_btn),
            );
        }

        tab
    }
}

/// A horizontal tab bar containing multiple tabs.
#[derive(IntoElement)]
pub struct TabBar {
    tabs: SmallVec<[AnyElement; 4]>,
    end_slot: Option<AnyElement>,
    scroll: Option<ScrollHandle>,
}

impl Default for TabBar {
    fn default() -> Self {
        Self::new()
    }
}

impl TabBar {
    pub fn new() -> Self {
        Self {
            tabs: SmallVec::new(),
            end_slot: None,
            scroll: None,
        }
    }

    pub fn tab(mut self, tab: impl IntoElement) -> Self {
        self.tabs.push(tab.into_any_element());
        self
    }

    /// Lets the owner scroll a tab into view when there are more than fit.
    pub fn track_scroll(mut self, handle: &ScrollHandle) -> Self {
        self.scroll = Some(handle.clone());
        self
    }

    pub fn end_slot(mut self, slot: impl IntoElement) -> Self {
        self.end_slot = Some(slot.into_any_element());
        self
    }
}

impl RenderOnce for TabBar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();

        let mut bar = div()
            .relative()
            .h_flex()
            .w_full()
            .h(rgitui_theme::rems_from_px(30.))
            .bg(colors.tab_bar_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .overflow_x_hidden();

        // Scrollable tab area
        let mut tab_area = div()
            .id("tab-area")
            .h_flex()
            .h_full()
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .when_some(self.scroll.as_ref(), |area, handle| {
                area.track_scroll(handle)
            });
        for tab in self.tabs {
            tab_area = tab_area.child(tab);
        }
        bar = bar.child(tab_area);

        // End slot (e.g., + button)
        if let Some(end) = self.end_slot {
            bar = bar.child(div().h_flex().px_1().child(end));
        }

        if let Some(handle) = self.scroll {
            bar = bar.child(Scrollbar::horizontal("tab-area-scrollbar", handle).overlay());
        }

        bar
    }
}
