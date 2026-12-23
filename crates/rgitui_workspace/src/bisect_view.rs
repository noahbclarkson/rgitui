use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, uniform_list, App, ClickEvent, Context, ElementId, EventEmitter, FocusHandle,
    InteractiveElement, ListSizingBehavior, ParentElement, Render, ScrollStrategy, SharedString,
    Styled, UniformListScrollHandle, WeakEntity, Window,
};
use rgitui_git::{BisectDecision, BisectLogEntry};
use rgitui_i18n::{t, tp};
use rgitui_settings::SettingsState;
use rgitui_theme::{rems_from_px, scaled_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, EmptyState, Label, LabelSize, Scrollbar, Tooltip,
};

use crate::keymap;
use crate::CommandId;

/// Events emitted by the bisect view.
#[derive(Debug, Clone)]
pub enum BisectViewEvent {
    /// User clicked a commit — scroll graph to it.
    CommitSelected(String),
    /// User pressed Escape — dismiss the panel.
    Dismissed,
    /// End the bisect and go back to where it was started.
    End,
}

/// A bisect viewer panel that shows the git bisect log.
pub struct BisectView {
    entries: Arc<Vec<BisectLogEntry>>,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    highlighted_row: Option<usize>,
}

impl EventEmitter<BisectViewEvent> for BisectView {}

impl BisectView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            entries: Arc::new(Vec::new()),
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            highlighted_row: None,
        }
    }

    pub fn set_entries(&mut self, entries: Vec<BisectLogEntry>, cx: &mut Context<Self>) {
        // Steps are only added at the end while a bisect runs.
        let continued = entries.starts_with(&self.entries);
        if !continued {
            self.highlighted_row = None;
            self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        } else if entries.len() > self.entries.len() {
            self.scroll_handle
                .scroll_to_item(entries.len() - 1, ScrollStrategy::Bottom);
        }
        self.entries = Arc::new(entries);
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.entries = Arc::new(Vec::new());
        self.highlighted_row = None;
        cx.notify();
    }

    pub fn has_data(&self) -> bool {
        !self.entries.is_empty()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    /// Compute good / bad / skip / start counts from the entries list.
    fn decision_counts(&self) -> (usize, usize, usize, usize) {
        let mut good = 0;
        let mut bad = 0;
        let mut skip = 0;
        let mut start = 0;
        for e in self.entries.iter() {
            match e.decision {
                BisectDecision::Good => good += 1,
                BisectDecision::Bad => bad += 1,
                BisectDecision::Skip => skip += 1,
                BisectDecision::Start => start += 1,
                BisectDecision::FirstBad | BisectDecision::PossibleFirstBad => {}
            }
        }
        (good, bad, skip, start)
    }

    /// Runs a keyboard command scoped to the shared `List` group.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        let count = self.entries.len();

        match cmd {
            CommandId::Cancel => cx.emit(BisectViewEvent::Dismissed),
            _ if count == 0 => {}
            CommandId::SelectNext => self.highlight_row(
                self.highlighted_row
                    .map_or(0, |row| (row + 1).min(count - 1)),
                ScrollStrategy::Nearest,
                cx,
            ),
            CommandId::SelectPrev => self.highlight_row(
                self.highlighted_row.map_or(0, |row| row.saturating_sub(1)),
                ScrollStrategy::Nearest,
                cx,
            ),
            CommandId::SelectFirst => self.highlight_row(0, ScrollStrategy::Top, cx),
            CommandId::SelectLast => self.highlight_row(count - 1, ScrollStrategy::Bottom, cx),
            CommandId::Confirm => {
                if let Some(entry) = self.highlighted_row.and_then(|row| self.entries.get(row)) {
                    cx.emit(BisectViewEvent::CommitSelected(entry.sha.clone()));
                }
            }
            // A command this view does not own falls through to the next handler
            // out, and finally to the focused text field.
            _ => cx.propagate(),
        }
    }

    /// Moves the keyboard highlight and scrolls it into view.
    fn highlight_row(&mut self, row: usize, strategy: ScrollStrategy, cx: &mut Context<Self>) {
        self.highlighted_row = Some(row);
        self.scroll_handle.scroll_to_item(row, strategy);
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>, count: usize) -> gpui::Div {
        let colors = cx.colors();
        let (good, bad, skip, start) = self.decision_counts();

        // Each count keeps its status colour only once it is non-zero, so the
        // header carries colour when there is something to see.
        div()
            .h_flex()
            .w_full()
            .h(rems_from_px(34.))
            .px_3()
            .gap_2()
            .flex_shrink_0()
            .bg(colors.toolbar_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(Label::new(t!("bisect.title")).title())
            .when(start > 0, |el| {
                el.child(
                    Label::new(t!("bisect.started"))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .child(div().flex_1())
            .child(
                Label::new(t!("bisect.bad", count = bad))
                    .size(LabelSize::XSmall)
                    .color(if bad > 0 { Color::Error } else { Color::Muted }),
            )
            .child(
                Label::new(t!("bisect.good", count = good))
                    .size(LabelSize::XSmall)
                    .color(if good > 0 {
                        Color::Success
                    } else {
                        Color::Muted
                    }),
            )
            .when(skip > 0, |el| {
                el.child(
                    Label::new(t!("bisect.skip", count = skip))
                        .size(LabelSize::XSmall)
                        .color(Color::Warning),
                )
            })
            .when(count > 0, |el| {
                el.child(
                    Label::new(tp!("bisect.entries", count))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
                .child(
                    Button::new("bisect-end", t!("bisect.end"))
                        .size(ButtonSize::Compact)
                        .style(ButtonStyle::Subtle)
                        .tooltip(t!("bisect.end.tooltip"))
                        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                            cx.emit(BisectViewEvent::End);
                        })),
                )
            })
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let editor_bg = cx.colors().editor_background;
        div()
            .id("bisect-view")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "BisectView List",
                    &["Menu", "BisectView"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(editor_bg)
            .child(self.render_header(cx, 0))
            .child(EmptyState::new(t!("bisect.empty")).description(t!("bisect.empty_hint")))
            .into_any_element()
    }
}

impl Render for BisectView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.entries.is_empty() {
            return self.render_empty_state(cx);
        }

        let entries = self.entries.clone();
        let count = entries.len();
        let view: WeakEntity<BisectView> = cx.weak_entity();

        let compactness = cx.global::<SettingsState>().settings().compactness;
        let row_height = scaled_px(compactness.spacing(24.0), window.rem_size());
        let highlighted_row = self.highlighted_row;

        let editor_bg = cx.colors().editor_background;
        let text_muted = cx.colors().text_muted;
        let hover_bg = cx.colors().ghost_element_hover;
        let active_bg = cx.colors().ghost_element_active;
        let highlight_bg = cx.colors().ghost_element_selected;
        let error_hsla = cx.status().error;
        let error_bg = cx.status().error_background;
        let success_hsla = cx.status().success;
        let warning_hsla = cx.status().warning;

        let list = uniform_list(
            "bisect-entries",
            count,
            move |range: Range<usize>, _window: &mut Window, cx: &mut App| {
                range
                    .map(|i| {
                        let entry = &entries[i];

                        let is_highlighted = highlighted_row == Some(i);
                        let is_result = entry.decision == BisectDecision::FirstBad;
                        let effective_bg = if is_highlighted {
                            highlight_bg
                        } else if is_result {
                            error_bg
                        } else {
                            editor_bg
                        };

                        let sha_display: SharedString =
                            entry.sha[..entry.sha.len().min(7)].to_string().into();

                        let decision_display = match entry.decision {
                            BisectDecision::Start => t!("bisect.decision.start"),
                            BisectDecision::Good => t!("bisect.decision.good"),
                            BisectDecision::Bad => t!("bisect.decision.bad"),
                            BisectDecision::Skip => t!("bisect.decision.skip"),
                            BisectDecision::FirstBad => t!("bisect.decision.first_bad"),
                            BisectDecision::PossibleFirstBad => {
                                t!("bisect.decision.possible_first_bad")
                            }
                        };

                        let decision_color = match entry.decision {
                            BisectDecision::Start => text_muted,
                            BisectDecision::Good => success_hsla,
                            BisectDecision::Bad | BisectDecision::FirstBad => error_hsla,
                            BisectDecision::Skip | BisectDecision::PossibleFirstBad => warning_hsla,
                        };

                        let subject_display: SharedString =
                            entry.subject.clone().unwrap_or_default().into();
                        let tooltip_text: SharedString = t!(
                            "bisect.entry.tooltip",
                            sha = entry.sha[..entry.sha.len().min(7)].to_string(),
                            decision = decision_display.clone(),
                            subject = subject_display.clone()
                        );

                        let view_click = view.clone();
                        let entry_sha = entry.sha.clone();

                        // The whole row reveals its commit, as Enter does.
                        div()
                            .id(ElementId::NamedInteger("bisect-entry".into(), i as u64))
                            .h_flex()
                            .h(row_height)
                            .w_full()
                            .px_3()
                            .gap_3()
                            .bg(effective_bg)
                            .when(!is_highlighted, |el| el.hover(move |s| s.bg(hover_bg)))
                            .active(move |s| s.bg(active_bg))
                            .cursor_pointer()
                            .tooltip(Tooltip::text(tooltip_text))
                            .on_click(move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                                let sha = entry_sha.clone();
                                view_click
                                    .update(cx, |this, cx| {
                                        this.highlighted_row = Some(i);
                                        cx.emit(BisectViewEvent::CommitSelected(sha));
                                        cx.notify();
                                    })
                                    .ok();
                            })
                            .child(
                                div()
                                    .w(rems_from_px(64.))
                                    .flex_shrink_0()
                                    .code_font_family(cx)
                                    .text_xs()
                                    .text_color(text_muted)
                                    .child(sha_display),
                            )
                            .child(
                                div()
                                    .w(rems_from_px(96.))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(decision_color)
                                    .child(decision_display),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(subject_display)
                                        .size(LabelSize::XSmall)
                                        .truncate(),
                                ),
                            )
                            .into_any_element()
                    })
                    .collect()
            },
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .flex_grow(1.0)
        .track_scroll(&self.scroll_handle);

        div()
            .id("bisect-view")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "BisectView List",
                    &["Menu", "BisectView"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(editor_bg)
            .child(self.render_header(cx, count))
            .child(list)
            .child(Scrollbar::vertical("bisect-scrollbar", self.scroll_handle.clone()).overlay())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bisect_view_event_debug() {
        let event = BisectViewEvent::Dismissed;
        assert_eq!(format!("{:?}", event), "Dismissed");

        let event = BisectViewEvent::CommitSelected("1234567".to_string());
        assert_eq!(format!("{:?}", event), "CommitSelected(\"1234567\")");
    }

    #[test]
    fn test_bisect_view_event_match() {
        let event = BisectViewEvent::CommitSelected("deadbeef".to_string());
        if let BisectViewEvent::CommitSelected(oid) = event {
            assert_eq!(oid, "deadbeef");
        } else {
            panic!("Expected CommitSelected");
        }

        let event = BisectViewEvent::Dismissed;
        if let BisectViewEvent::Dismissed = event {
            // expected
        } else {
            panic!("Expected Dismissed");
        }
    }
}
