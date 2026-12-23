use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, px, uniform_list, App, ClickEvent, Context, ElementId, EventEmitter, FocusHandle,
    ListSizingBehavior, Render, ScrollStrategy, SharedString, UniformListScrollHandle, WeakEntity,
    Window,
};
use rgitui_git::ReflogEntryInfo;
use rgitui_i18n::{t, tp};
use rgitui_settings::SettingsState;
use rgitui_theme::{rems_from_px, scaled_px, ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    ButtonSize, EmptyState, IconButton, IconName, Label, LabelSize, Scrollbar, Tooltip,
};

use crate::keymap;
use crate::workspace::ReflogSource;
use crate::CommandId;

/// Splits a reflog message into the operation git recorded and what it says
/// about it: `"checkout: moving from main to topic"` becomes
/// `("checkout", "moving from main to topic")`. The operation gets a column of
/// its own so the list can be scanned for resets and checkouts by eye.
fn split_reflog_message(message: &str) -> (Option<&str>, &str) {
    match message.split_once(": ") {
        Some((action, rest)) if !action.is_empty() && !action.contains('\n') => {
            (Some(action), rest)
        }
        _ => (None, message),
    }
}

/// Events emitted by the reflog view.
#[derive(Debug, Clone)]
pub enum ReflogViewEvent {
    CommitSelected(String),
    Dismissed,
    CopyOID(String),
    CheckoutCommit(String),
    ResetHard(String),
    ResetSoft(String),
}

/// What can be done to the commit a reflog entry recorded — the recovery the
/// reflog exists for. Offered on the row while hovered and by key on the
/// keyboard-selected row; the resets go through the workspace's confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReflogAction {
    CopySha,
    Checkout,
    ResetSoft,
    ResetHard,
}

impl ReflogAction {
    /// Every action, in the order the row shows them: the destructive one last.
    const ALL: [ReflogAction; 4] = [
        ReflogAction::CopySha,
        ReflogAction::Checkout,
        ReflogAction::ResetSoft,
        ReflogAction::ResetHard,
    ];

    fn from_command(cmd: CommandId) -> Option<Self> {
        match cmd {
            CommandId::ReflogCopySha => Some(ReflogAction::CopySha),
            CommandId::ReflogCheckout => Some(ReflogAction::Checkout),
            CommandId::ReflogResetSoft => Some(ReflogAction::ResetSoft),
            CommandId::ReflogResetHard => Some(ReflogAction::ResetHard),
            _ => None,
        }
    }

    fn command(self) -> CommandId {
        match self {
            ReflogAction::CopySha => CommandId::ReflogCopySha,
            ReflogAction::Checkout => CommandId::ReflogCheckout,
            ReflogAction::ResetSoft => CommandId::ReflogResetSoft,
            ReflogAction::ResetHard => CommandId::ReflogResetHard,
        }
    }

    fn icon(self) -> IconName {
        match self {
            ReflogAction::CopySha => IconName::Copy,
            ReflogAction::Checkout => IconName::Check,
            ReflogAction::ResetSoft => IconName::Undo,
            ReflogAction::ResetHard => IconName::Trash,
        }
    }

    fn tooltip(self) -> SharedString {
        match self {
            ReflogAction::CopySha => t!("reflog.action.copy_sha"),
            ReflogAction::Checkout => t!("reflog.action.checkout"),
            ReflogAction::ResetSoft => t!("reflog.action.reset_soft"),
            ReflogAction::ResetHard => t!("reflog.action.reset_hard"),
        }
    }

    fn is_destructive(self) -> bool {
        self == ReflogAction::ResetHard
    }

    fn event(self, oid: String) -> ReflogViewEvent {
        match self {
            ReflogAction::CopySha => ReflogViewEvent::CopyOID(oid),
            ReflogAction::Checkout => ReflogViewEvent::CheckoutCommit(oid),
            ReflogAction::ResetSoft => ReflogViewEvent::ResetSoft(oid),
            ReflogAction::ResetHard => ReflogViewEvent::ResetHard(oid),
        }
    }
}

/// Group name the row's hover actions key their visibility on.
const REFLOG_ROW_GROUP: &str = "reflog-row";

/// Where the entry at `row` of `before` is in `after`, a later reading of the
/// same reflog: newer entries are added above it, and the oldest drop out.
fn row_in_later_reading(
    before: &[ReflogEntryInfo],
    after: &[ReflogEntryInfo],
    row: usize,
) -> Option<usize> {
    let entry = before.get(row)?;
    let key = |entry: &ReflogEntryInfo| (entry.new_oid, entry.old_oid, entry.time);
    after.iter().position(|other| key(other) == key(entry))
}

/// A reflog viewer panel that shows HEAD reflog entries.
pub struct ReflogView {
    entries: Arc<Vec<ReflogEntryInfo>>,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    selected_row: Option<usize>,
    highlighted_row: Option<usize>,
    /// What `entries` were read for.
    source: Option<ReflogSource>,
}

impl EventEmitter<ReflogViewEvent> for ReflogView {}

impl ReflogView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            entries: Arc::new(Vec::new()),
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            selected_row: None,
            highlighted_row: None,
            source: None,
        }
    }

    /// What the entries on screen were read for.
    pub(crate) fn source(&self) -> Option<&ReflogSource> {
        self.source.as_ref()
    }

    /// Show `entries`, read for `source`. The reflog only grows at the top, so
    /// the rows picked out before stay picked out where they have moved to.
    pub(crate) fn set_entries(
        &mut self,
        entries: Vec<ReflogEntryInfo>,
        source: ReflogSource,
        cx: &mut Context<Self>,
    ) {
        let same_checkout = self
            .source
            .as_ref()
            .is_some_and(|previous| previous.same_checkout(&source));
        let moved = |row: Option<usize>| {
            row.filter(|_| same_checkout)
                .and_then(|row| row_in_later_reading(&self.entries, &entries, row))
        };
        self.highlighted_row = moved(self.highlighted_row);
        self.selected_row = moved(self.selected_row);
        self.entries = Arc::new(entries);
        self.source = Some(source);
        if self.highlighted_row.is_none() {
            self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.entries = Arc::new(Vec::new());
        self.source = None;
        self.highlighted_row = None;
        self.selected_row = None;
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

    /// Runs a keyboard command scoped to the shared `List` group.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        let count = self.entries.len();

        match cmd {
            CommandId::Cancel => cx.emit(ReflogViewEvent::Dismissed),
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
                    cx.emit(ReflogViewEvent::CommitSelected(entry.new_oid.to_string()));
                }
            }
            cmd if ReflogAction::from_command(cmd).is_some() => {
                if let (Some(action), Some(entry)) = (
                    ReflogAction::from_command(cmd),
                    self.highlighted_row.and_then(|row| self.entries.get(row)),
                ) {
                    cx.emit(action.event(entry.new_oid.to_string()));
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

    fn render_empty_state(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let editor_bg = cx.colors().editor_background;

        div()
            .id("reflog-view")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "ReflogView List",
                    &["Menu", "ReflogView"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(editor_bg)
            .child(self.render_header(None, cx))
            .child(EmptyState::new(t!("reflog.empty")).description(t!("reflog.hint")))
            .into_any_element()
    }

    /// The view's title bar: what it shows and, once loaded, how many entries.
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
            .child(Label::new(t!("reflog.title")).title())
            .child(
                Label::new(SharedString::new_static("HEAD"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(div().flex_1())
            .when_some(count, |el, count| {
                el.child(
                    Label::new(tp!("reflog.entries", count))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .into_any_element()
    }
}

impl Render for ReflogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();

        if self.entries.is_empty() {
            return self.render_empty_state(cx);
        }

        let entries = self.entries.clone();
        let count = entries.len();
        let view: WeakEntity<ReflogView> = cx.weak_entity();

        let editor_bg = colors.editor_background;
        let text_muted = colors.text_muted;
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;

        let compactness = cx.global::<SettingsState>().settings().compactness;
        let row_height = scaled_px(compactness.spacing(24.0), window.rem_size());
        let highlighted_row = self.highlighted_row;
        let selected_row = self.selected_row;

        let selected_bg = colors.ghost_element_selected;
        let highlight_bg = colors.ghost_element_active;

        let list = uniform_list(
            "reflog-entries",
            count,
            move |range: Range<usize>, _window: &mut Window, cx: &mut App| {
                range
                    .map(|i| {
                        let entry = &entries[i];

                        let is_highlighted = highlighted_row == Some(i);
                        let is_selected = selected_row == Some(i);
                        let effective_bg = if is_selected {
                            selected_bg
                        } else if is_highlighted {
                            highlight_bg
                        } else {
                            editor_bg
                        };

                        let new_sha_display: SharedString = entry.new_short_id.clone().into();
                        let message_str = entry.message.clone().unwrap_or_default();
                        let (action, detail) = split_reflog_message(&message_str);
                        let action_display: SharedString =
                            action.unwrap_or_default().to_string().into();
                        let message_display: SharedString = detail.to_string().into();
                        let committer_display: SharedString = entry.committer.clone().into();
                        let time_display: SharedString =
                            super::time::format_relative_time_abbreviated(entry.time.timestamp());

                        let tooltip_text: SharedString = t!(
                            "reflog.entry.tooltip",
                            from = if entry.old_short_id.is_empty() {
                                "0000000".to_string()
                            } else {
                                entry.old_short_id.clone()
                            },
                            to = entry.new_short_id.clone(),
                            message = message_str.clone(),
                            committer = entry.committer.clone()
                        );

                        let view_click = view.clone();
                        let entry_oid = entry.new_oid.to_string();

                        // The whole row reveals its commit in the graph when
                        // clicked, as Enter does.
                        let view_actions = view.clone();
                        let action_oid = entry.new_oid.to_string();
                        let action_tint = if is_selected {
                            selected_bg
                        } else if is_highlighted {
                            highlight_bg
                        } else {
                            hover_bg
                        };
                        let mut actions = div()
                            .h_full()
                            .h_flex()
                            .pl(px(6.))
                            .pr(px(4.))
                            .gap(px(2.))
                            .bg(action_tint);
                        for action in ReflogAction::ALL {
                            if action.is_destructive() {
                                // Space before the destructive action, so a
                                // near-miss on the others does not land on it.
                                actions = actions.child(div().w(px(6.)).flex_shrink_0());
                            }
                            let view_action = view_actions.clone();
                            let oid = action_oid.clone();
                            actions = actions.child(
                                IconButton::new(
                                    ElementId::NamedInteger(
                                        format!("reflog-action-{action:?}").into(),
                                        i as u64,
                                    ),
                                    action.icon(),
                                )
                                .size(ButtonSize::Compact)
                                .color(if action.is_destructive() {
                                    Color::Error
                                } else {
                                    Color::Muted
                                })
                                .tooltip_fn(keymap::command_tooltip(
                                    action.tooltip(),
                                    action.command(),
                                ))
                                .on_click(
                                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                        cx.stop_propagation();
                                        let event = action.event(oid.clone());
                                        view_action
                                            .update(cx, |this, cx| {
                                                this.highlighted_row = Some(i);
                                                this.selected_row = Some(i);
                                                cx.emit(event);
                                                cx.notify();
                                            })
                                            .ok();
                                    },
                                ),
                            );
                        }
                        // Over the end of the row, not in a column of their
                        // own: the message keeps the full width until the
                        // pointer reaches for an action.
                        let hover_actions = div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .h_full()
                            .invisible()
                            .group_hover(REFLOG_ROW_GROUP, |s| s.visible())
                            .bg(editor_bg)
                            .child(actions);

                        div()
                            .id(ElementId::NamedInteger("reflog-entry".into(), i as u64))
                            .group(REFLOG_ROW_GROUP)
                            .relative()
                            .h_flex()
                            .h(row_height)
                            .w_full()
                            .px_3()
                            .gap_3()
                            .bg(effective_bg)
                            .when(!is_selected && !is_highlighted, |el| {
                                el.hover(move |s| s.bg(hover_bg))
                            })
                            .active(move |s| s.bg(active_bg))
                            .cursor_pointer()
                            .tooltip(Tooltip::text(tooltip_text))
                            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                let oid = entry_oid.clone();
                                view_click
                                    .update(cx, |this, cx| {
                                        this.highlighted_row = Some(i);
                                        this.selected_row = Some(i);
                                        // Focus follows the click, so the row's
                                        // keys work on it straight away.
                                        this.focus_handle.focus(window, cx);
                                        cx.emit(ReflogViewEvent::CommitSelected(oid));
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
                                    .child(new_sha_display),
                            )
                            .child(
                                div().w(rems_from_px(112.)).flex_shrink_0().min_w_0().child(
                                    Label::new(action_display)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(message_display)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Default)
                                        .truncate(),
                                ),
                            )
                            .child(
                                div().w(rems_from_px(120.)).flex_shrink_0().min_w_0().child(
                                    Label::new(committer_display)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                            )
                            .child(
                                div()
                                    .w(rems_from_px(72.))
                                    .flex_shrink_0()
                                    .flex()
                                    .justify_end()
                                    .child(
                                        Label::new(time_display)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    ),
                            )
                            .child(hover_actions)
                            .into_any_element()
                    })
                    .collect()
            },
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .flex_grow(1.0)
        .track_scroll(&self.scroll_handle);

        div()
            .id("reflog-view")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "ReflogView List",
                    &["Menu", "ReflogView"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(editor_bg)
            .child(self.render_header(Some(count), cx))
            .child(list)
            .child(Scrollbar::vertical("reflog-scrollbar", self.scroll_handle.clone()).overlay())
            .into_any_element()
    }
}

/// The reflog view's share of the heap census.
#[cfg(feature = "perf")]
impl ReflogView {
    /// Records the reflog entries this view retains.
    pub(crate) fn census(&self, census: &mut rgitui_perf::Census) -> usize {
        census.enter("entries", &self.entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picked_row_is_followed_as_the_reflog_grows() {
        let entry = |byte: u8| ReflogEntryInfo {
            new_oid: git2::Oid::from_bytes(&[byte; 20]).unwrap(),
            old_oid: git2::Oid::ZERO_SHA1,
            new_short_id: String::new(),
            old_short_id: String::new(),
            message: None,
            committer: String::new(),
            time: chrono::DateTime::UNIX_EPOCH,
        };
        let before = [entry(2), entry(1)];
        let after = [entry(4), entry(3), entry(2), entry(1)];
        assert_eq!(row_in_later_reading(&before, &after, 0), Some(2));
        assert_eq!(row_in_later_reading(&before, &after[..3], 0), Some(2));
        // No longer listed, or another reflog altogether.
        assert_eq!(row_in_later_reading(&after, &before, 0), None);
        assert_eq!(
            row_in_later_reading(&before, &[entry(7), entry(8)], 1),
            None
        );
    }

    #[test]
    fn a_reflog_message_splits_into_its_operation_and_detail() {
        assert_eq!(
            split_reflog_message("checkout: moving from main to topic"),
            (Some("checkout"), "moving from main to topic")
        );
        assert_eq!(
            split_reflog_message("commit (amend): fix: typo"),
            (Some("commit (amend)"), "fix: typo")
        );
    }

    #[test]
    fn a_reflog_message_without_an_operation_is_all_detail() {
        assert_eq!(split_reflog_message("initial"), (None, "initial"));
        assert_eq!(split_reflog_message(""), (None, ""));
    }

    #[test]
    fn test_reflog_view_event_debug() {
        let event = ReflogViewEvent::Dismissed;
        assert_eq!(format!("{:?}", event), "Dismissed");

        let event = ReflogViewEvent::CommitSelected("deadbeef".to_string());
        assert_eq!(format!("{:?}", event), "CommitSelected(\"deadbeef\")");
    }

    #[test]
    fn test_reflog_view_event_match() {
        let event = ReflogViewEvent::CommitSelected("123456".to_string());
        if let ReflogViewEvent::CommitSelected(oid) = event {
            assert_eq!(oid, "123456");
        } else {
            panic!("Expected CommitSelected");
        }

        let event = ReflogViewEvent::Dismissed;
        if let ReflogViewEvent::Dismissed = event {
            // expected
        } else {
            panic!("Expected Dismissed");
        }
    }
}
