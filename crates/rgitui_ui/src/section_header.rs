use gpui::prelude::*;
use gpui::{div, AnyElement, App, SharedString, Window};
use rgitui_theme::Color;

use crate::{Icon, IconName, IconSize, Label, LabelSize};

/// A title for a group of rows in a panel, menu or dialog.
///
/// Quiet by design, after Zed's `ListSubHeader`: a muted 12px label at the
/// regular weight, an optional muted icon and count, and an end slot for the
/// section's own actions. The rows below carry the content; the header only
/// names the group. For a header that collapses its section, use
/// [`crate::Disclosure`].
#[derive(IntoElement)]
pub struct SectionHeader {
    label: SharedString,
    icon: Option<IconName>,
    count: Option<SharedString>,
    end_slot: Option<AnyElement>,
}

impl SectionHeader {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            icon: None,
            count: None,
            end_slot: None,
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// A number shown after the label, e.g. the rows in the section.
    pub fn count(mut self, count: usize) -> Self {
        self.count = Some(count.to_string().into());
        self
    }

    /// Right-aligned actions or metadata for the section.
    pub fn end_slot(mut self, slot: impl IntoElement) -> Self {
        self.end_slot = Some(slot.into_any_element());
        self
    }
}

impl RenderOnce for SectionHeader {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h_6()
            .px_2()
            .gap_1p5()
            .when_some(self.icon, |row, icon| {
                row.child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
            })
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(self.label)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .when_some(self.count, |row, count| {
                row.child(
                    Label::new(count)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .single_line(),
                )
            })
            .when_some(self.end_slot, |row, slot| {
                row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_0p5()
                        .child(slot),
                )
            })
    }
}
