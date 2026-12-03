use gpui::prelude::*;
use gpui::{div, px, App, ClickEvent, SharedString, Window};
use rgitui_theme::{ActiveTheme, MotionDuration, StyledExt};

use crate::{EnterFrom, Icon, IconName, IconSize, KeyBinding, Label, LabelSize, MotionExt};

pub struct ContextMenuItem {
    label: SharedString,
    icon: Option<IconName>,
    destructive: bool,
    disabled: bool,
    is_separator: bool,
    shortcut: Option<SharedString>,
    on_click: Option<crate::ClickHandler>,
}

impl ContextMenuItem {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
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
        self.on_click = Some(Box::new(handler));
        self
    }
}

// TODO(audit): UX-13 — add keyboard navigation + focus handling (FocusHandle,
// Up/Down to move a highlighted index, Enter to activate, Esc to dismiss,
// type-ahead, focus transfer on open). Deferred: large framework migration to a
// stateful component; ref Zed crates/ui/src/components/context_menu.rs.
#[derive(IntoElement)]
pub struct ContextMenu {
    items: Vec<ContextMenuItem>,
    min_width: f32,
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
}

impl RenderOnce for ContextMenu {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        // Dividers in a popover use the full border colour: the variant is
        // tuned for panels and can match the popover's own surface.
        let separator = colors.border;

        // Rows sit inset 4px inside the menu's edge, Zed-style, so their
        // rounded hover background never touches the menu border.
        let mut menu = div()
            .v_flex()
            .min_w(px(self.min_width))
            .p_1()
            .elevation_2(cx);

        for (i, item) in self.items.into_iter().enumerate() {
            if item.is_separator {
                menu = menu.child(div().mx_neg_1().my_1().h(px(1.)).bg(separator));
                continue;
            }

            let disabled = item.disabled;
            let mut row = div()
                .id(gpui::ElementId::NamedInteger("ctx-item".into(), i as u64))
                .h_flex()
                .w_full()
                .h_7()
                .px_2()
                .gap_3()
                .rounded_medium();

            if disabled {
                row = row.cursor_not_allowed();
            } else {
                row = row
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .cursor_pointer();
                if let Some(on_click) = item.on_click {
                    row = row.on_click(on_click);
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

            if let Some(shortcut) = item.shortcut {
                row = row.child(KeyBinding::new(shortcut).color(if disabled {
                    crate::Color::Disabled
                } else {
                    crate::Color::Muted
                }));
            }

            menu = menu.child(row);
        }

        menu.enter_from_with(
            "context-menu-entrance",
            EnterFrom::Above,
            MotionDuration::Fast,
        )
    }
}
