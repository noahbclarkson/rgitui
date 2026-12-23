use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, uniform_list, App, ClickEvent, Context, ElementId, EventEmitter, FocusHandle,
    ListSizingBehavior, Render, ScrollStrategy, SharedString, UniformListScrollHandle, WeakEntity,
    Window,
};
use rgitui_git::SubmoduleInfo;
use rgitui_i18n::{t, tp};
use rgitui_theme::{rems_from_px, scaled_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, EmptyState, Label, LabelSize, Scrollbar, Tooltip,
};

use crate::keymap;
use crate::CommandId;

/// Where a submodule stands, as the list shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubmoduleState {
    NotInitialized,
    UpToDate,
    Modified,
    NotCheckedOut,
    NoCommit,
}

impl SubmoduleState {
    fn of(sub: &SubmoduleInfo) -> Self {
        if !sub.is_initialized {
            return Self::NotInitialized;
        }
        match (&sub.head_oid, &sub.workdir_oid) {
            (Some(head), Some(workdir)) if head == workdir => Self::UpToDate,
            (Some(_), Some(_)) => Self::Modified,
            (Some(_), None) => Self::NotCheckedOut,
            (None, _) => Self::NoCommit,
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::NotInitialized => t!("submodules.state.not_initialized"),
            Self::UpToDate => t!("submodules.state.up_to_date"),
            Self::Modified => t!("submodules.state.modified"),
            Self::NotCheckedOut => t!("submodules.state.not_checked_out"),
            Self::NoCommit => t!("submodules.state.no_commit"),
        }
    }

    /// Up to date is the quiet state; anything that wants attention keeps a
    /// colour.
    fn color(self) -> Color {
        match self {
            Self::UpToDate | Self::NoCommit => Color::Muted,
            Self::Modified => Color::Modified,
            Self::NotInitialized | Self::NotCheckedOut => Color::Warning,
        }
    }

    /// The one action that would move the submodule towards up to date.
    fn action(self, name: &str) -> Option<(SharedString, SubmoduleViewEvent)> {
        match self {
            Self::NotInitialized => Some((
                t!("submodules.action.init"),
                SubmoduleViewEvent::UpdateSubmodule(name.to_string()),
            )),
            Self::Modified | Self::NotCheckedOut => Some((
                t!("submodules.action.update"),
                SubmoduleViewEvent::UpdateSubmodule(name.to_string()),
            )),
            Self::UpToDate | Self::NoCommit => None,
        }
    }
}

/// Events emitted by the submodule view.
#[derive(Debug, Clone)]
pub enum SubmoduleViewEvent {
    /// Clone the submodule if need be, and check out the recorded commit.
    UpdateSubmodule(String),
    /// The same for every submodule.
    UpdateAll,
    Dismissed,
}

/// A submodule viewer panel that shows submodule status.
pub struct SubmoduleView {
    submodules: Arc<Vec<SubmoduleInfo>>,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    highlighted_row: Option<usize>,
}

impl EventEmitter<SubmoduleViewEvent> for SubmoduleView {}

impl SubmoduleView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            submodules: Arc::new(Vec::new()),
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            highlighted_row: None,
        }
    }

    pub fn set_submodules(&mut self, submodules: Vec<SubmoduleInfo>, cx: &mut Context<Self>) {
        // The list is read again after every change to the repository.
        let highlighted = self
            .highlighted_row
            .and_then(|row| self.submodules.get(row))
            .and_then(|sub| submodules.iter().position(|other| other.name == sub.name));
        self.submodules = Arc::new(submodules);
        self.highlighted_row = highlighted;
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.submodules = Arc::new(Vec::new());
        self.highlighted_row = None;
        cx.notify();
    }

    pub fn has_data(&self) -> bool {
        !self.submodules.is_empty()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    /// Runs a keyboard command scoped to the shared `List` group.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        let count = self.submodules.len();

        match cmd {
            CommandId::Cancel => cx.emit(SubmoduleViewEvent::Dismissed),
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
            // Enter runs the highlighted row's action, as its button does.
            CommandId::Confirm => {
                if let Some((_, event)) = self
                    .highlighted_row
                    .and_then(|row| self.submodules.get(row))
                    .and_then(|sub| SubmoduleState::of(sub).action(&sub.name))
                {
                    cx.emit(event);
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

    fn render_header(&self, count: Option<usize>, cx: &mut Context<Self>) -> gpui::AnyElement {
        let colors = cx.colors();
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
            .child(Label::new(t!("submodules.title")).title())
            .child(div().flex_1())
            .when_some(count, |el, count| {
                el.child(
                    Label::new(tp!("submodules.count", count))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .when(
                self.submodules
                    .iter()
                    .any(|sub| SubmoduleState::of(sub).action(&sub.name).is_some()),
                |el| {
                    el.child(
                        Button::new("submodules-update-all", t!("submodules.action.update_all"))
                            .size(ButtonSize::Compact)
                            .style(ButtonStyle::Subtle)
                            .tooltip(t!("submodules.action.update_all.tooltip"))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(SubmoduleViewEvent::UpdateAll);
                            })),
                    )
                },
            )
            .into_any_element()
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let editor_bg = cx.colors().editor_background;

        div()
            .id("submodule-view")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "SubmoduleView List",
                    &["Menu", "SubmoduleView"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(editor_bg)
            .child(self.render_header(None, cx))
            .child(EmptyState::new(t!("submodules.empty")).description(t!("submodules.empty_hint")))
            .into_any_element()
    }
}

impl Render for SubmoduleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();

        if self.submodules.is_empty() {
            return self.render_empty_state(cx);
        }

        let submodules = self.submodules.clone();
        let count = submodules.len();
        let view: WeakEntity<SubmoduleView> = cx.weak_entity();

        let editor_bg = colors.editor_background;
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        let highlight_bg = colors.ghost_element_selected;

        let row_height = scaled_px(28.0, window.rem_size());
        let highlighted_row = self.highlighted_row;

        let list = uniform_list(
            "submodule-entries",
            count,
            move |range: Range<usize>, _window: &mut Window, cx: &mut App| {
                range
                    .map(|i| {
                        let sub = &submodules[i];
                        let state = SubmoduleState::of(sub);

                        let is_highlighted = highlighted_row == Some(i);
                        let effective_bg = if is_highlighted {
                            highlight_bg
                        } else {
                            editor_bg
                        };

                        let name_display: SharedString = sub.name.clone().into();
                        let path_display: SharedString =
                            sub.path.to_string_lossy().to_string().into();
                        let commit_display: SharedString = sub
                            .workdir_oid
                            .as_ref()
                            .map(|oid| format!("{:.7}", oid))
                            .unwrap_or_default()
                            .into();
                        let branch_display: SharedString =
                            sub.branch.clone().unwrap_or_default().into();

                        let tooltip_text: SharedString = t!(
                            "submodules.entry.tooltip",
                            name = sub.name.clone(),
                            path = sub.path.to_string_lossy().to_string(),
                            url = sub.url.clone(),
                            state = state.label()
                        );

                        let view_click = view.clone();
                        let view_action = view.clone();
                        let action = state.action(&sub.name);

                        div()
                            .id(ElementId::NamedInteger("submodule-entry".into(), i as u64))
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
                                view_click
                                    .update(cx, |this, cx| {
                                        this.highlighted_row = Some(i);
                                        cx.notify();
                                    })
                                    .ok();
                            })
                            .child(
                                div().w(rems_from_px(160.)).flex_shrink_0().min_w_0().child(
                                    Label::new(name_display).size(LabelSize::XSmall).truncate(),
                                ),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(path_display)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                            )
                            .child(
                                div().w(rems_from_px(120.)).flex_shrink_0().min_w_0().child(
                                    Label::new(branch_display)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                            )
                            .child(
                                div()
                                    .w(rems_from_px(64.))
                                    .flex_shrink_0()
                                    .code_font_family(cx)
                                    .text_xs()
                                    .child(
                                        Label::new(commit_display)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    ),
                            )
                            .child(
                                div().w(rems_from_px(112.)).flex_shrink_0().min_w_0().child(
                                    Label::new(state.label())
                                        .size(LabelSize::XSmall)
                                        .color(state.color())
                                        .truncate(),
                                ),
                            )
                            .child(div().w(rems_from_px(88.)).flex_shrink_0().flex().justify_end().when_some(
                                action,
                                |el, (label, event)| {
                                    el.child(
                                        Button::new(
                                            ElementId::NamedInteger(
                                                "submodule-action".into(),
                                                i as u64,
                                            ),
                                            label,
                                        )
                                        .size(ButtonSize::Compact)
                                        .style(ButtonStyle::Subtle)
                                        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                            cx.stop_propagation();
                                            let event = event.clone();
                                            view_action
                                                .update(cx, |_, cx| cx.emit(event))
                                                .ok();
                                        }),
                                    )
                                },
                            ))
                            .into_any_element()
                    })
                    .collect()
            },
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .flex_grow(1.0)
        .track_scroll(&self.scroll_handle);

        div()
            .id("submodule-view")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "SubmoduleView List",
                    &["Menu", "SubmoduleView"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(editor_bg)
            .child(self.render_header(Some(count), cx))
            .child(list)
            .child(Scrollbar::vertical("submodule-scrollbar", self.scroll_handle.clone()).overlay())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submodule(initialized: bool, head: Option<&str>, workdir: Option<&str>) -> SubmoduleInfo {
        SubmoduleInfo {
            name: "lib".into(),
            path: "vendor/lib".into(),
            url: String::new(),
            branch: None,
            head_oid: head.map(str::to_string),
            index_oid: None,
            workdir_oid: workdir.map(str::to_string),
            is_initialized: initialized,
        }
    }

    #[test]
    fn each_submodule_state_offers_the_action_that_fixes_it() {
        let cases = [
            (
                submodule(false, Some("a"), None),
                SubmoduleState::NotInitialized,
                true,
            ),
            (
                submodule(true, Some("a"), Some("a")),
                SubmoduleState::UpToDate,
                false,
            ),
            (
                submodule(true, Some("a"), Some("b")),
                SubmoduleState::Modified,
                true,
            ),
            (
                submodule(true, Some("a"), None),
                SubmoduleState::NotCheckedOut,
                true,
            ),
            (
                submodule(true, None, Some("b")),
                SubmoduleState::NoCommit,
                false,
            ),
        ];
        for (sub, state, has_action) in cases {
            assert_eq!(SubmoduleState::of(&sub), state);
            assert_eq!(state.action(&sub.name).is_some(), has_action, "{state:?}");
        }
    }

    #[test]
    fn test_submodule_view_event_debug() {
        let event = SubmoduleViewEvent::Dismissed;
        assert_eq!(format!("{:?}", event), "Dismissed");

        let event = SubmoduleViewEvent::UpdateSubmodule("libs/git2".to_string());
        assert_eq!(format!("{:?}", event), "UpdateSubmodule(\"libs/git2\")");

        let event = SubmoduleViewEvent::UpdateAll;
        assert_eq!(format!("{:?}", event), "UpdateAll");
    }

    #[test]
    fn test_submodule_view_event_match() {
        let event = SubmoduleViewEvent::UpdateSubmodule("path/to/sub".to_string());
        if let SubmoduleViewEvent::UpdateSubmodule(path) = event {
            assert_eq!(path, "path/to/sub");
        } else {
            panic!("Expected UpdateSubmodule");
        }

        let event = SubmoduleViewEvent::Dismissed;
        if let SubmoduleViewEvent::Dismissed = event {
            // expected
        } else {
            panic!("Expected Dismissed");
        }
    }
}
