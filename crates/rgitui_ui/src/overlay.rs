//! The frame for overlays that are not form dialogs: the command palette,
//! the repository opener, the theme editor, the rebase editor and the
//! shortcuts sheet. Form dialogs use [`crate::Modal`], which is drawn from the
//! same pieces, so every layer over the window shares one backdrop, one card
//! radius, one header style and one entrance.
//!
//! Build the card with [`overlay_card`], put an [`OverlayHeader`] and the
//! content in it, then hand it to [`overlay`], which adds the backdrop and the
//! entrance motion (none under Reduce Motion).

use gpui::prelude::*;
use gpui::{div, relative, AnyElement, App, Div, ElementId, SharedString, Stateful, Window};
use rgitui_theme::{modal_backdrop, rems_from_px, ActiveTheme, Color, StyledExt};

use crate::{EnterFrom, Icon, IconName, IconSize, Label, MotionExt};

/// Where an overlay's card sits in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayPlacement {
    /// Centred: dialogs, editors, sheets.
    Center,
    /// Near the top, so its results grow downward: the palette and pickers.
    Top,
}

/// The card of an overlay: the modal surface, the large radius, capped to the
/// window so its content scrolls instead of leaving it. Give it a width and
/// children, then pass it to [`overlay`].
pub fn overlay_card(id: impl Into<ElementId>, cx: &App) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .v_flex()
        .max_h(relative(0.9))
        .max_w(relative(0.95))
        .elevation_3(cx)
        .overflow_hidden()
}

/// The backdrop centring `card` with the entrance motion. `id` names the
/// backdrop and keys the entrance, so give each overlay its own. Attach a
/// dismiss handler to the returned backdrop with `on_mouse_down`; the card
/// occludes it, so a press inside the card never reaches it.
pub fn overlay(
    id: impl Into<ElementId>,
    placement: OverlayPlacement,
    card: Stateful<Div>,
) -> Stateful<Div> {
    let id: ElementId = id.into();
    let entrance = ElementId::from(SharedString::from(format!("{id}-entrance")));
    let backdrop = div()
        .id(id)
        .occlude()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .justify_center()
        .bg(modal_backdrop());
    let backdrop = match placement {
        OverlayPlacement::Center => backdrop.items_center(),
        OverlayPlacement::Top => backdrop.items_start().pt(relative(0.12)),
    };
    backdrop.child(card.enter_from(entrance, EnterFrom::Below))
}

/// The header every overlay and dialog uses: an optional muted icon, the
/// title, an optional muted line under it, and an optional end slot (a close
/// button, a count).
#[derive(IntoElement)]
pub struct OverlayHeader {
    icon: Option<IconName>,
    title: SharedString,
    description: Option<SharedString>,
    end: Option<AnyElement>,
    divider: bool,
}

impl OverlayHeader {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            icon: None,
            title: title.into(),
            description: None,
            end: None,
            divider: false,
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Something at the right end of the header, such as a close button.
    pub fn end(mut self, end: impl IntoElement) -> Self {
        self.end = Some(end.into_any_element());
        self
    }

    /// Rule the header off from the content below: for overlays whose body
    /// is a list or an editor rather than a form.
    pub fn divider(mut self) -> Self {
        self.divider = true;
        self
    }
}

impl RenderOnce for OverlayHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let border = cx.colors().border;
        div()
            .flex()
            .flex_row()
            .flex_none()
            .items_start()
            .gap_2()
            .px_4()
            .pt_3()
            .pb_2()
            .when(self.divider, |row| row.border_b_1().border_color(border))
            .when_some(self.icon, |row, icon| {
                // As tall as the title's first line, so the icon centres on it.
                row.child(
                    div()
                        .h_flex()
                        .flex_none()
                        .h(rems_from_px(24.))
                        .child(Icon::new(icon).size(IconSize::Medium).color(Color::Muted)),
                )
            })
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(Label::new(self.title).title())
                    .when_some(self.description, |col, description| {
                        col.child(Label::new(description).body().color(Color::Muted))
                    }),
            )
            .children(self.end)
    }
}
