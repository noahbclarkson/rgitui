use gpui::prelude::*;
use gpui::{div, rems, AnyElement, App, SharedString, Window};
use rgitui_theme::Color;

use crate::{Icon, IconName, IconSize, Label, LabelSize};

/// What an empty pane or list shows instead of content.
///
/// Small and quiet, after Zed's empty panels: an optional muted icon, one
/// line saying what is missing, an optional line saying how to get it, and an
/// optional action that does it. No card, border or background — the empty
/// state must not look heavier than the content it stands in for.
///
/// It centres itself in the space its parent gives it; for a short list put
/// it in a container with a modest fixed height or top padding rather than
/// stretching it over a whole pane.
#[derive(IntoElement)]
pub struct EmptyState {
    title: SharedString,
    icon: Option<IconName>,
    description: Option<SharedString>,
    action: Option<AnyElement>,
}

impl EmptyState {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            icon: None,
            description: None,
            action: None,
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// A second line saying how to fill the space.
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// One control that fixes the emptiness, usually a `Button`.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .p_4()
            .when_some(self.icon, |col, icon| {
                col.child(
                    div().pb_1().child(
                        Icon::new(icon)
                            .size(IconSize::Medium)
                            .color(Color::Disabled),
                    ),
                )
            })
            // The text lines take the panel's width (capped for readability)
            // so they wrap and stay centred; as bare flex items in a centring
            // column they kept their natural width and ran past the edges of
            // a narrow panel.
            .child(
                div().w_full().max_w(rems(28.)).text_center().child(
                    Label::new(self.title)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
            .when_some(self.description, |col, description| {
                col.child(
                    div().w_full().max_w(rems(28.)).text_center().child(
                        Label::new(description)
                            .size(LabelSize::XSmall)
                            .color(Color::Placeholder),
                    ),
                )
            })
            .when_some(self.action, |col, action| {
                col.child(div().pt_2().child(action))
            })
    }
}
