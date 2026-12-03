use gpui::prelude::*;
use gpui::{div, App, SharedString, Window};
use rgitui_theme::{ActiveTheme, Color, StyledExt};

use crate::{Label, LabelSize};

/// A keyboard shortcut shown next to the action it triggers.
///
/// Takes the binding already formatted for display (the workspace formats
/// keystrokes for the platform, e.g. `Ctrl+Shift+P`), so this crate stays free
/// of keymap knowledge.
///
/// The default rendering is quiet muted text, the way Zed shows bindings in
/// menus, tooltips and palettes: the binding is secondary to the action's
/// name. [`KeyBinding::chip`] adds a keycap background for a binding that
/// stands on its own, such as a "Ctrl+Shift+P Commands" hint in a title bar.
#[derive(IntoElement)]
pub struct KeyBinding {
    keys: SharedString,
    size: LabelSize,
    color: Color,
    chip: bool,
}

impl KeyBinding {
    pub fn new(keys: impl Into<SharedString>) -> Self {
        Self {
            keys: keys.into(),
            size: LabelSize::XSmall,
            color: Color::Muted,
            chip: false,
        }
    }

    pub fn size(mut self, size: LabelSize) -> Self {
        self.size = size;
        self
    }

    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    /// Draw the binding as a keycap. Use for a stand-alone hint, not for a
    /// binding that already sits beside its action's name.
    pub fn chip(mut self) -> Self {
        self.chip = true;
        self
    }
}

impl RenderOnce for KeyBinding {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let label = Label::new(self.keys)
            .size(self.size)
            .color(self.color)
            .single_line();

        let el = div().flex().flex_none().items_center();
        if self.chip {
            el.px_1()
                .rounded_small()
                .bg(cx.colors().ghost_element_hover)
                .child(label)
        } else {
            el.child(label)
        }
    }
}
