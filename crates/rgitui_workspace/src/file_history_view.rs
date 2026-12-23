use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, relative, uniform_list, App, ClickEvent, Context, ElementId, EventEmitter, FocusHandle,
    ListSizingBehavior, Render, ScrollStrategy, SharedString, UniformListScrollHandle, WeakEntity,
    Window,
};
use rgitui_git::FileHistoryEntry;
use rgitui_i18n::{t, tp};
use rgitui_settings::SettingsState;
use rgitui_theme::{rems_from_px, scaled_px, ActiveTheme, StyledExt};
use rgitui_ui::{EmptyState, Scrollbar, Tooltip};

use crate::keymap;
use crate::CommandId;

/// Events emitted by the file history view.
#[derive(Debug, Clone, PartialEq)]
pub enum FileHistoryViewEvent {
    /// Show this commit, with the file as it was called then.
    CommitSelected {
        oid: git2::Oid,
        path: PathBuf,
    },
    Dismissed,
    SwitchToBlame,
    SwitchToDiff,
}

/// A file history viewer panel that shows commits touching a specific file.
pub struct FileHistoryView {
    commits: Arc<Vec<FileHistoryEntry>>,
    file_path: Option<String>,
    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    selected_row: Option<usize>,
    highlighted_row: Option<usize>,
}

impl EventEmitter<FileHistoryViewEvent> for FileHistoryView {}

impl FileHistoryView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            commits: Arc::new(Vec::new()),
            file_path: None,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            selected_row: None,
            highlighted_row: None,
        }
    }

    pub fn set_history(
        &mut self,
        commits: Vec<FileHistoryEntry>,
        file_path: String,
        cx: &mut Context<Self>,
    ) {
        // New history for the file already shown keeps the reader's place.
        let same_file = self.file_path.as_deref() == Some(file_path.as_str());
        self.commits = Arc::new(commits);
        self.file_path = Some(file_path);
        if same_file {
            let last = self.commits.len().checked_sub(1);
            self.highlighted_row = self
                .highlighted_row
                .zip(last)
                .map(|(row, last)| row.min(last));
            self.selected_row = self.selected_row.zip(last).map(|(row, last)| row.min(last));
        } else {
            self.highlighted_row = None;
            self.selected_row = None;
            self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.commits = Arc::new(Vec::new());
        self.file_path = None;
        self.highlighted_row = None;
        self.selected_row = None;
        cx.notify();
    }

    pub fn has_data(&self) -> bool {
        !self.commits.is_empty()
    }

    pub fn file_path(&self) -> Option<&str> {
        self.file_path.as_deref()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    /// Runs a keyboard command scoped to `FileHistoryView` or to the shared
    /// `List` group. Esc navigates back to the diff rather than dismissing, so
    /// the view owns `HistoryShowDiff` instead of leaning on `menu::Cancel`.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        let count = self.commits.len();

        match cmd {
            CommandId::HistoryShowDiff => cx.emit(FileHistoryViewEvent::SwitchToDiff),
            CommandId::HistoryShowBlame => cx.emit(FileHistoryViewEvent::SwitchToBlame),
            CommandId::Cancel => cx.emit(FileHistoryViewEvent::Dismissed),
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
                if let Some(row) = self.highlighted_row {
                    self.open_commit(row, cx);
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

    /// Show the commit on row `row` in the graph.
    fn open_commit(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.commits.get(row) {
            cx.emit(FileHistoryViewEvent::CommitSelected {
                oid: entry.commit.oid,
                path: entry.path.clone(),
            });
        }
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let editor_bg = cx.colors().editor_background;

        div()
            .id("file-history-view")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "FileHistoryView List",
                    &["Menu", "FileHistoryView"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(editor_bg)
            .child(
                EmptyState::new(t!("file_history.empty"))
                    .description(t!("file_history.empty_hint")),
            )
            .into_any_element()
    }
}

impl Render for FileHistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.commits.is_empty() {
            return self.render_empty_state(cx);
        }

        let colors = cx.colors();
        let commits = self.commits.clone();
        let shown_path = PathBuf::from(self.file_path.clone().unwrap_or_default());
        let count = commits.len();
        let view: WeakEntity<FileHistoryView> = cx.weak_entity();

        let editor_bg = colors.editor_background;
        let text_color = colors.text;
        let text_muted = colors.text_muted;
        let text_placeholder = colors.text_placeholder;
        let ghost_hover = colors.ghost_element_hover;
        let selected_bg = colors.ghost_element_selected;
        let highlight_bg = colors.ghost_element_active;

        let compactness = cx.global::<SettingsState>().settings().compactness;
        let row_height = scaled_px(compactness.spacing(24.0), window.rem_size());
        let author_width = scaled_px(150., window.rem_size());
        let highlighted_row = self.highlighted_row;
        let selected_row = self.selected_row;

        let list = uniform_list(
            "file-history-commits",
            count,
            move |range: Range<usize>, _window: &mut Window, cx: &mut App| {
                range
                    .map(|i| {
                        let commit = &commits[i].commit;
                        // The name it had then, on the commits where that is
                        // not the name it has now.
                        let earlier_name = (commits[i].path != shown_path)
                            .then(|| commits[i].path.display().to_string());

                        let effective_bg = if selected_row == Some(i) {
                            selected_bg
                        } else if highlighted_row == Some(i) {
                            highlight_bg
                        } else {
                            editor_bg
                        };

                        let view_row = view.clone();
                        let view_commit = view.clone();

                        div()
                            .id(ElementId::NamedInteger(
                                "file-history-commit".into(),
                                i as u64,
                            ))
                            .h_flex()
                            .h(row_height)
                            .w_full()
                            .px_2()
                            .gap_3()
                            .bg(effective_bg)
                            .hover(move |s| s.bg(ghost_hover))
                            .text_xs()
                            .on_click(move |event: &ClickEvent, _: &mut Window, cx: &mut App| {
                                view_row
                                    .update(cx, |this, cx| {
                                        this.highlighted_row = Some(i);
                                        this.selected_row = Some(i);
                                        if event.click_count() >= 2 {
                                            this.open_commit(i, cx);
                                        }
                                        cx.notify();
                                    })
                                    .ok();
                            })
                            .child(
                                div()
                                    .id(ElementId::NamedInteger(
                                        "file-history-sha".into(),
                                        i as u64,
                                    ))
                                    .flex_shrink_0()
                                    .code_font_family(cx)
                                    .text_color(text_muted)
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(text_color).underline())
                                    .tooltip(Tooltip::text(t!("blame.show_commit")))
                                    .on_click(
                                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                            view_commit
                                                .update(cx, |this, cx| this.open_commit(i, cx))
                                                .ok();
                                        },
                                    )
                                    .child(SharedString::from(commit.short_id.clone())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(text_color)
                                    .child(SharedString::from(commit.summary.clone())),
                            )
                            .children(earlier_name.map(|name| {
                                div()
                                    .max_w(relative(0.3))
                                    .flex_shrink_0()
                                    .truncate()
                                    .text_color(text_placeholder)
                                    .child(t!("file_history.earlier_name", path = name))
                            }))
                            .child(
                                div()
                                    .w(author_width)
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(text_muted)
                                    .child(SharedString::from(commit.author.name.clone())),
                            )
                            .child(
                                div()
                                    .w(rems_from_px(64.))
                                    .flex_shrink_0()
                                    .flex()
                                    .justify_end()
                                    .text_color(text_placeholder)
                                    .child(super::time::format_relative_time_abbreviated(
                                        commit.time.timestamp(),
                                    )),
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
            .id("file-history-view")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "FileHistoryView List",
                    &["Menu", "FileHistoryView"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .v_flex()
            .size_full()
            .bg(editor_bg)
            .child(crate::blame_view::file_view_header(
                self.file_path.as_deref(),
                tp!("file_history.commits", count),
                cx,
            ))
            .child(list)
            .child(
                Scrollbar::vertical("file-history-scrollbar", self.scroll_handle.clone()).overlay(),
            )
            .into_any_element()
    }
}

/// The file history view's share of the heap census.
///
/// A second full commit list, independent of the graph's: `set_history` takes
/// ownership of what the git layer produced rather than sharing the project's
/// snapshot, so on a long-lived file this is thousands of `CommitInfo`s that
/// no other node accounts for.
#[cfg(feature = "perf")]
impl FileHistoryView {
    /// Records the commit list this view retains.
    pub(crate) fn census(&self, census: &mut rgitui_perf::Census) -> usize {
        census.enter("commits", &self.commits)
    }
}
