use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{
    div, px, ClickEvent, Context, ElementId, Entity, EventEmitter, FocusHandle, FontWeight, Render,
    SharedString, Window,
};
use rgitui_i18n::{key, t};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    overlay, overlay_card, scrollable, Button, ButtonSize, ButtonStyle, Icon, IconButton, IconName,
    IconSize, Label, LabelSize, OverlayHeader, OverlayPlacement, TextInput, TextInputEvent,
};

use crate::dialog_frame::field_note;
use crate::folder_picker::{pick_folder, typed_path, FolderPick};
use crate::keymap;
use crate::CommandId;

#[derive(Debug, Clone)]
pub enum RepoOpenerEvent {
    OpenRepo(PathBuf),
    /// Create a repository in this folder and open it.
    InitRepository(PathBuf),
    Dismissed,
    ShowCloneDialog,
}

pub struct RepoOpener {
    editor: Entity<TextInput>,
    /// The path typed is for a new repository rather than for one to open.
    creating: bool,
    /// The system has no folder dialog, which the field says.
    no_folder_dialog: bool,
    recent_repos: Vec<PathBuf>,
    filtered_indices: Vec<usize>,
    selected_index: Option<usize>,
    visible: bool,
    /// Set when the picker is opened without a window to hand focus over
    /// with; the next render moves focus into the path field.
    focus_requested: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<RepoOpenerEvent> for RepoOpener {}

impl RepoOpener {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut ti = TextInput::new(cx);
            ti.set_placeholder_message(key!("repo_opener.enter_repo_path.placeholder"));
            // It filters the recent list: Escape clears it first, then closes.
            ti.set_clear_on_escape(true);
            ti
        });
        cx.subscribe(
            &editor,
            |this: &mut Self, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit => {
                    this.try_open(cx);
                }
                TextInputEvent::Blurred => {}
                TextInputEvent::Changed(_) => {
                    this.update_filter(cx);
                    cx.notify();
                }
            },
        )
        .detach();

        Self {
            editor,
            creating: false,
            no_folder_dialog: false,
            recent_repos: Vec::new(),
            filtered_indices: Vec::new(),
            selected_index: None,
            visible: false,
            focus_requested: false,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visible = !self.visible;
        if self.visible {
            self.editor.update(cx, |e, cx| e.clear(cx));
            self.selected_index = None;
            self.creating = false;
            self.no_folder_dialog = false;
            self.recent_repos = cx
                .global::<rgitui_settings::SettingsState>()
                .settings()
                .recent_repos
                .clone();
            self.update_filter(cx);
            self.editor.update(cx, |e, cx| e.focus(window, cx));
        }
        cx.notify();
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Opens or closes the picker from somewhere without a window. Opening it
    /// still puts the cursor in the path field, on the next frame.
    pub fn toggle_visible(&mut self, cx: &mut Context<Self>) {
        self.visible = !self.visible;
        self.focus_requested = self.visible;
        if self.visible {
            self.editor.update(cx, |e, cx| e.clear(cx));
            self.selected_index = None;
            self.creating = false;
            self.no_folder_dialog = false;
            self.recent_repos = cx
                .global::<rgitui_settings::SettingsState>()
                .settings()
                .recent_repos
                .clone();
            self.update_filter(cx);
        }
        cx.notify();
    }

    /// Asks for a path to be typed because the system has no folder dialog to
    /// pick one with: of a repository to open, or with `creating` of a folder
    /// to make one in.
    pub(crate) fn ask_for_path(&mut self, creating: bool, cx: &mut Context<Self>) {
        self.visible = false;
        self.toggle_visible(cx);
        self.creating = creating;
        self.no_folder_dialog = true;
        if creating {
            self.recent_repos.clear();
            self.update_filter(cx);
        }
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        self.editor.update(cx, |e, cx| e.clear(cx));
        cx.emit(RepoOpenerEvent::Dismissed);
        cx.notify();
    }

    fn update_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.editor.read(cx).text().to_lowercase();
        if query.is_empty() {
            self.filtered_indices = (0..self.recent_repos.len()).collect();
        } else {
            self.filtered_indices = self
                .recent_repos
                .iter()
                .enumerate()
                .filter(|(_, path)| {
                    let path_str = path.to_string_lossy().to_lowercase();
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    path_str.contains(&query) || name.contains(&query)
                })
                .map(|(i, _)| i)
                .collect();
        }
        match self.selected_index {
            Some(_) if self.filtered_indices.is_empty() => self.selected_index = None,
            Some(index) => {
                self.selected_index = Some(index.min(self.filtered_indices.len() - 1));
            }
            None => {}
        }
    }

    fn try_open(&mut self, cx: &mut Context<Self>) {
        let path = if let Some(selected_index) = self.selected_index {
            match self.filtered_indices.get(selected_index) {
                Some(&idx) => self.recent_repos[idx].clone(),
                None => return,
            }
        } else {
            let query = self.editor.read(cx).text();
            if query.trim().is_empty() {
                return;
            }
            typed_path(query)
        };

        self.visible = false;
        self.editor.update(cx, |e, cx| e.clear(cx));
        cx.emit(if self.creating {
            RepoOpenerEvent::InitRepository(path)
        } else {
            RepoOpenerEvent::OpenRepo(path)
        });
        cx.notify();
    }

    fn browse_folder(&mut self, cx: &mut Context<Self>) {
        let title = if self.creating {
            t!("workspace.home.init.title")
        } else {
            t!("repo_opener.browse.title")
        };
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let pick = pick_folder(title).await;
            this.update(cx, |this, cx| {
                match pick {
                    FolderPick::Picked(path) => {
                        this.editor.update(cx, |e, cx| {
                            e.set_text(path.to_string_lossy().into_owned(), cx)
                        });
                        this.selected_index = None;
                        this.try_open(cx);
                    }
                    FolderPick::Unavailable => this.no_folder_dialog = true,
                    FolderPick::Cancelled => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Runs a keyboard command scoped to `RepoOpener` or to the shared `List`
    /// group.
    ///
    /// Enter is propagated so the path field's own submission opens the
    /// highlighted repository exactly once.
    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            CommandId::SelectPrev => self.select_row(
                match self.selected_index {
                    Some(index) if index > 0 => index - 1,
                    Some(index) => index,
                    None => self.filtered_indices.len().saturating_sub(1),
                },
                cx,
            ),
            CommandId::SelectNext => self.select_row(
                match self.selected_index {
                    Some(index) if index + 1 < self.filtered_indices.len() => index + 1,
                    Some(index) => index,
                    None => 0,
                },
                cx,
            ),
            CommandId::SelectFirst => self.select_row(0, cx),
            CommandId::SelectLast => {
                self.select_row(self.filtered_indices.len().saturating_sub(1), cx)
            }
            _ => cx.propagate(),
        }
    }

    /// Moves the highlight within the filtered list.
    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.filtered_indices.is_empty() {
            return;
        }
        self.selected_index = Some(row.min(self.filtered_indices.len() - 1));
        cx.notify();
    }
}

impl Render for RepoOpener {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("repo-opener").into_any_element();
        }
        if std::mem::take(&mut self.focus_requested) {
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }

        let colors = cx.colors().clone();

        let mut modal = overlay_card("repo-opener-modal", cx)
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(el, "RepoOpener List", &["Menu"], cx, Self::dispatch_command)
            })
            .w(px(500.))
            .max_h(px(480.));

        modal = modal.child(
            OverlayHeader::new(if self.creating {
                t!("repo_opener.create.title")
            } else {
                t!("common.open_repository")
            })
            .icon(IconName::Folder)
            .divider()
            .end(
                IconButton::new("repo-opener-close-btn", IconName::X)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .tooltip_fn(keymap::command_tooltip(
                        t!("common.cancel"),
                        CommandId::Cancel,
                    ))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dismiss(cx);
                    })),
            ),
        );

        modal = modal.child(
            div()
                .px(px(16.))
                .py(px(12.))
                .v_flex()
                .gap(px(8.))
                .child(
                    Label::new(t!("repo_opener.repo_path"))
                        .caption()
                        .color(Color::Muted),
                )
                .child(
                    div()
                        .h_flex()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .h_flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    Icon::new(IconName::Folder)
                                        .size(IconSize::Small)
                                        .color(Color::Muted),
                                )
                                .child(div().flex_1().child(self.editor.clone())),
                        )
                        .child(
                            Button::new("browse-folder", t!("common.browse"))
                                .style(ButtonStyle::Subtle)
                                .icon(IconName::Folder)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.browse_folder(cx);
                                })),
                        )
                        .child(
                            Button::new("clone-repo", t!("common.clone"))
                                .style(ButtonStyle::Subtle)
                                .icon(IconName::Plus)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.visible = false;
                                    this.editor.update(cx, |e, cx| e.clear(cx));
                                    cx.emit(RepoOpenerEvent::ShowCloneDialog);
                                    cx.notify();
                                })),
                        ),
                )
                .when(self.no_folder_dialog, |el| {
                    el.child(field_note(Some(t!("folder_picker.unavailable")), None))
                }),
        );

        if self.creating {
            // Nothing to pick from: the folder may not even exist yet.
        } else if !self.recent_repos.is_empty() {
            modal = modal.child(
                div()
                    .h_flex()
                    .w_full()
                    .px(px(16.))
                    .pt(px(4.))
                    .pb(px(8.))
                    .border_t_1()
                    .border_color(colors.border)
                    .items_center()
                    .child(
                        Label::new(t!("common.recent_repositories"))
                            .caption()
                            .color(Color::Muted),
                    ),
            );

            let mut results = div()
                .id("repo-opener-results")
                .v_flex()
                .w_full()
                .px(px(8.))
                .max_h(px(260.));

            for (display_idx, &repo_idx) in self.filtered_indices.iter().enumerate() {
                let repo_path = &self.recent_repos[repo_idx];
                let repo_name: SharedString = repo_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| repo_path.to_string_lossy().to_string())
                    .into();
                let repo_path_display: SharedString =
                    repo_path.to_string_lossy().to_string().into();
                let is_selected = self.selected_index == Some(display_idx);
                let path_clone = repo_path.clone();

                let hover_bg = colors.ghost_element_hover;
                let selected_bg = colors.element_selected;

                let row = div()
                    .id(ElementId::NamedInteger(
                        "repo-opener-item".into(),
                        display_idx as u64,
                    ))
                    .h_flex()
                    .w_full()
                    .px(px(16.))
                    .py(px(12.))
                    .gap(px(12.))
                    .rounded_medium()
                    .cursor_pointer()
                    .when(is_selected, move |el| el.bg(selected_bg))
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let path = path_clone.clone();
                        this.visible = false;
                        this.editor.update(cx, |e, cx| e.clear(cx));
                        cx.emit(RepoOpenerEvent::OpenRepo(path));
                        cx.notify();
                    }))
                    .child(Icon::new(IconName::Folder).size(IconSize::Small).color(
                        if is_selected {
                            Color::Accent
                        } else {
                            Color::Muted
                        },
                    ))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                Label::new(repo_name)
                                    .body()
                                    .weight(FontWeight::MEDIUM)
                                    .truncate(),
                            )
                            .child(
                                div().min_w_0().code_font_family(cx).child(
                                    Label::new(repo_path_display)
                                        .caption()
                                        .color(Color::Muted)
                                        .truncate_start(),
                                ),
                            ),
                    );

                results = results.child(row);
            }

            if self.filtered_indices.is_empty() {
                results = results.child(
                    div()
                        .w_full()
                        .py(px(24.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .v_flex()
                        .gap(px(8.))
                        .child(
                            Icon::new(IconName::Search)
                                .size(IconSize::Large)
                                .color(Color::Placeholder),
                        )
                        .child(
                            Label::new(t!("repo_opener.no_match_repos"))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                );
            }

            modal = modal.child(scrollable("repo-opener-scroll", results));
        } else {
            modal = modal.child(
                div()
                    .w_full()
                    .py(px(32.))
                    .border_t_1()
                    .border_color(colors.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .v_flex()
                    .gap(px(8.))
                    .child(
                        Icon::new(IconName::Folder)
                            .size(IconSize::Large)
                            .color(Color::Placeholder),
                    )
                    .child(
                        Label::new(t!("repo_opener.no_recent_repos"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            );
        }

        modal = modal.child(
            div()
                .h_flex()
                .justify_end()
                .gap(px(8.))
                .px(px(16.))
                .py(px(12.))
                .border_t_1()
                .border_color(colors.border)
                .child(
                    Button::new("cancel-open", t!("common.cancel"))
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.dismiss(cx);
                        })),
                )
                .child(
                    Button::new(
                        "open-repo",
                        if self.creating {
                            t!("common.create")
                        } else {
                            t!("repo_opener.open")
                        },
                    )
                    .style(ButtonStyle::Primary)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.try_open(cx);
                    })),
                ),
        );

        overlay("repo-opener-backdrop", OverlayPlacement::Center, modal)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.dismiss(cx);
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_repo_opener_event_debug() {
        let event = RepoOpenerEvent::Dismissed;
        assert_eq!(format!("{:?}", event), "Dismissed");

        let event = RepoOpenerEvent::OpenRepo(PathBuf::from("/tmp/repo"));
        assert_eq!(format!("{:?}", event), "OpenRepo(\"/tmp/repo\")");
    }

    #[test]
    fn test_repo_opener_event_match() {
        let event = RepoOpenerEvent::OpenRepo(PathBuf::from("/tmp/repo"));
        if let RepoOpenerEvent::OpenRepo(path) = event {
            assert_eq!(path, PathBuf::from("/tmp/repo"));
        } else {
            panic!("Expected OpenRepo");
        }

        let event = RepoOpenerEvent::Dismissed;
        if let RepoOpenerEvent::Dismissed = event {
            // expected
        } else {
            panic!("Expected Dismissed");
        }
    }
}
