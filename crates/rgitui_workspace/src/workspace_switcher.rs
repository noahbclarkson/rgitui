//! The workspace switcher: saved workspaces, then recent repositories, in a
//! filterable list over the window.

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{div, px, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Render, Window};
use rgitui_i18n::{key, t, tp};
use rgitui_settings::{SettingsState, StoredWorkspace};
use rgitui_ui::{Picker, PickerEvent, PickerRow, PickerText};

use crate::dialog_frame::backdrop;
use crate::keymap;
use crate::CommandId;

/// Row ids carry what the row stands for, so a selection says what to open.
const WORKSPACE_PREFIX: &str = "workspace:";
const REPO_PREFIX: &str = "repo:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceSwitcherEvent {
    OpenWorkspace(String),
    OpenRepo(PathBuf),
}

/// What a picked row id stands for.
pub(crate) fn parse_switcher_id(id: &str) -> Option<WorkspaceSwitcherEvent> {
    if let Some(workspace) = id.strip_prefix(WORKSPACE_PREFIX) {
        return Some(WorkspaceSwitcherEvent::OpenWorkspace(workspace.to_string()));
    }
    id.strip_prefix(REPO_PREFIX)
        .map(|path| WorkspaceSwitcherEvent::OpenRepo(PathBuf::from(path)))
}

/// The switcher's rows: every saved workspace, pinned first, then the recent
/// repositories. The workspace that is open is marked rather than left out,
/// so the list always reads the same.
pub(crate) fn switcher_rows(
    workspaces: &[StoredWorkspace],
    recent_repos: &[PathBuf],
    active_workspace: Option<&str>,
) -> Vec<PickerRow> {
    let workspace_rows = workspaces.iter().map(|workspace| {
        let repos = workspace
            .repos
            .iter()
            .map(|repo| folder_name(repo))
            .collect::<Vec<_>>()
            .join(", ");
        let mut row = PickerRow::new(
            format!("{WORKSPACE_PREFIX}{}", workspace.id),
            workspace.name.clone(),
        )
        .trailing(tp!(
            "workspace_switcher.repositories",
            workspace.repos.len()
        ));
        if !repos.is_empty() {
            row = row.secondary(repos);
        }
        if workspace.pinned {
            row = row.badge(t!("workspace_switcher.pinned"));
        }
        if active_workspace == Some(workspace.id.as_str()) {
            row = row.badge(t!("workspace_switcher.current"));
        }
        row
    });
    let repo_rows = recent_repos.iter().map(|path| {
        PickerRow::new(
            format!("{REPO_PREFIX}{}", path.display()),
            folder_name(path),
        )
        .secondary(path.display().to_string())
        .trailing(t!("workspace_switcher.repository"))
    });
    workspace_rows.chain(repo_rows).collect()
}

fn folder_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

pub struct WorkspaceSwitcher {
    picker: Entity<Picker>,
    visible: bool,
    /// Set when opened without a window; the next render resets and focuses
    /// the picker.
    reset_requested: bool,
    focus_handle: FocusHandle,
}

impl EventEmitter<WorkspaceSwitcherEvent> for WorkspaceSwitcher {}

impl WorkspaceSwitcher {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let picker = cx.new(|cx| {
            let mut picker = Picker::new(cx);
            picker.set_text(
                PickerText {
                    placeholder: key!("workspace_switcher.placeholder"),
                    empty_none: key!("workspace_switcher.empty"),
                    empty_filter: key!("workspace_switcher.empty"),
                    empty_query: key!("workspace_switcher.no_match"),
                    refreshable: false,
                },
                cx,
            );
            picker
        });
        cx.subscribe(
            &picker,
            |this: &mut Self, _, event: &PickerEvent, cx| match event {
                PickerEvent::Selected(id) => {
                    if let Some(open) = parse_switcher_id(id) {
                        this.dismiss(cx);
                        cx.emit(open);
                    }
                }
                PickerEvent::Dismissed => this.dismiss(cx),
                PickerEvent::RefreshRequested => {}
            },
        )
        .detach();
        Self {
            picker,
            visible: false,
            reset_requested: false,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Opens the switcher on the saved workspaces and recent repositories,
    /// or closes it.
    pub fn toggle(&mut self, active_workspace: Option<&str>, cx: &mut Context<Self>) {
        if self.visible {
            self.dismiss(cx);
            return;
        }
        let rows = cx
            .try_global::<SettingsState>()
            .map(|state| {
                switcher_rows(
                    &state.listed_workspaces(),
                    &state.settings().recent_repos,
                    active_workspace,
                )
            })
            .unwrap_or_default();
        let selected = active_workspace.map(|id| format!("{WORKSPACE_PREFIX}{id}").into());
        self.picker.update(cx, |picker, cx| {
            picker.set_rows(rows, cx);
            picker.set_selected(selected, cx);
        });
        self.visible = true;
        self.reset_requested = true;
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.visible {
            self.visible = false;
            cx.notify();
        }
    }

    fn dispatch_command(&mut self, cmd: CommandId, _window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            CommandId::Cancel => self.dismiss(cx),
            _ => cx.propagate(),
        }
    }
}

impl Render for WorkspaceSwitcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().id("workspace-switcher").into_any_element();
        }
        if std::mem::take(&mut self.reset_requested) {
            self.picker
                .update(cx, |picker, cx| picker.reset(window, cx));
        }
        let background = backdrop();
        div()
            .id("workspace-switcher")
            .track_focus(&self.focus_handle)
            .map(|el| {
                keymap::bind_actions(
                    el,
                    "WorkspaceSwitcher",
                    &["Menu"],
                    cx,
                    Self::dispatch_command,
                )
            })
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(72.))
            .bg(background)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.dismiss(cx)))
            .child(
                div()
                    .id("workspace-switcher-card")
                    .w(px(560.))
                    .max_w(gpui::relative(0.9))
                    .on_click(|_: &ClickEvent, _, cx| cx.stop_propagation())
                    .child(self.picker.clone()),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rgitui_settings::LayoutSettings;

    fn workspace(id: &str, name: &str, repos: &[&str], pinned: bool) -> StoredWorkspace {
        StoredWorkspace {
            id: id.into(),
            name: name.into(),
            repos: repos.iter().map(PathBuf::from).collect(),
            active_repo_index: 0,
            layout: LayoutSettings::default(),
            created_at: Utc::now(),
            last_opened_at: Utc::now(),
            pinned,
            named_by_user: false,
        }
    }

    #[test]
    fn workspaces_come_before_recent_repositories() {
        let rows = switcher_rows(
            &[workspace("a", "Alpha", &["/src/a"], false)],
            &[PathBuf::from("/src/b")],
            None,
        );
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_ref()).collect();
        assert_eq!(ids, ["workspace:a", "repo:/src/b"]);
        assert_eq!(rows[0].secondary.as_deref(), Some("a"));
        assert_eq!(rows[1].primary.as_ref(), "b");
    }

    #[test]
    fn the_open_and_pinned_workspaces_are_marked() {
        let rows = switcher_rows(
            &[
                workspace("a", "Alpha", &[], true),
                workspace("b", "Beta", &[], false),
            ],
            &[],
            Some("b"),
        );
        assert_eq!(rows[0].badges.len(), 1);
        assert_eq!(rows[1].badges.len(), 1);
        assert!(
            rows[0].secondary.is_none(),
            "an empty workspace lists no repositories"
        );
    }

    #[test]
    fn a_picked_row_says_what_to_open() {
        assert_eq!(
            parse_switcher_id("workspace:abc"),
            Some(WorkspaceSwitcherEvent::OpenWorkspace("abc".into()))
        );
        assert_eq!(
            parse_switcher_id("repo:/src/a"),
            Some(WorkspaceSwitcherEvent::OpenRepo(PathBuf::from("/src/a")))
        );
        assert_eq!(parse_switcher_id("other"), None);
    }
}
