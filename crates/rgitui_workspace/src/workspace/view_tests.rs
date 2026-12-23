//! The workspace driven in a headless window: where the keyboard goes, and
//! where the outcome of an operation shows.

use gpui::{AppContext as _, Context, Entity, Window};
use rgitui_git::{GitProject, OperationFailure};
use rgitui_test_support::{TempRepo, ViewTest};

use super::{BottomPanelMode, FocusedPanel, RightPanelMode, Workspace};
use crate::{CommandId, ConfirmAction};

fn open(repos: &[&TempRepo]) -> ViewTest<Workspace> {
    let mut workspace = ViewTest::open(|_: &mut Window, cx: &mut Context<Workspace>| {
        rgitui_settings::init_test(cx);
        let bindings = crate::keymap::loader::load_from_content("", cx).bindings;
        cx.bind_keys(bindings);
        let mut workspace = Workspace::new(cx);
        for repo in repos {
            workspace.open_repo(repo.path().to_path_buf(), cx).unwrap();
        }
        workspace
    });
    settle(&mut workspace);
    workspace
}

/// Focus is handed over on the frame after the one that drew a change.
fn settle(workspace: &mut ViewTest<Workspace>) {
    for _ in 0..3 {
        workspace.app().run_until_parked();
        workspace.draw();
        let window = workspace.handle().into();
        workspace.app().update(|cx| {
            cx.update_window(window, |_, window, cx| window.simulate_next_frame(cx))
                .unwrap()
        });
    }
}

fn press(workspace: &mut ViewTest<Workspace>, keys: &str) {
    workspace.simulate_keystroke(keys);
    settle(workspace);
}

fn palette_open(workspace: &ViewTest<Workspace>) -> bool {
    workspace.read(|workspace, cx| workspace.overlays.command_palette.read(cx).is_visible())
}

fn dialog_open(workspace: &ViewTest<Workspace>) -> bool {
    workspace.read(|workspace, cx| workspace.dialogs.confirm_dialog.read(cx).is_visible())
}

/// The palette's shortcut works over a dialog. Closing it used to leave the
/// dialog on screen with neither Escape nor Enter reaching it.
#[test]
fn closing_the_palette_over_a_dialog_gives_the_dialog_the_keyboard_back() {
    let repo = TempRepo::with_commits(1);
    let mut workspace = open(&[&repo]);
    workspace.update(|workspace, _, cx| {
        workspace.confirm_for_all_tabs(ConfirmAction::PullAll, cx);
    });
    settle(&mut workspace);

    press(&mut workspace, "secondary-shift-p");
    assert!(palette_open(&workspace));
    press(&mut workspace, "escape");
    assert!(!palette_open(&workspace) && dialog_open(&workspace));

    press(&mut workspace, "escape");
    assert!(!dialog_open(&workspace));
    press(&mut workspace, "secondary-shift-p");
    assert!(
        palette_open(&workspace),
        "the panels have the keyboard back"
    );
}

/// A view with nothing to show still takes focus when it is asked to. Drawn
/// without its focus handle, it left every shortcut dead.
#[test]
fn shortcuts_work_from_an_empty_view() {
    let repo = TempRepo::init();
    let mut workspace = open(&[&repo]);
    workspace.update(|workspace, window, cx| {
        workspace.focus_panel(FocusedPanel::Graph, window, cx);
    });
    assert_palette_toggles(&mut workspace, "the graph");
    for mode in [
        BottomPanelMode::Diff,
        BottomPanelMode::Blame,
        BottomPanelMode::FileHistory,
        BottomPanelMode::Reflog,
        BottomPanelMode::Submodules,
        BottomPanelMode::Bisect,
        BottomPanelMode::Worktrees,
    ] {
        workspace.update(|workspace, window, cx| {
            workspace.tabs[0].bottom_panel_mode = mode;
            workspace.focus_panel(FocusedPanel::DiffViewer, window, cx);
        });
        assert_palette_toggles(&mut workspace, &format!("{mode:?}"));
    }
    for mode in [
        RightPanelMode::Details,
        RightPanelMode::Issues,
        RightPanelMode::PullRequests,
        RightPanelMode::BranchHealth,
        RightPanelMode::Stashes,
    ] {
        workspace.update(|workspace, window, cx| {
            workspace.tabs[0].right_panel_mode = mode;
            workspace.focus_panel(FocusedPanel::DetailPanel, window, cx);
        });
        assert_palette_toggles(&mut workspace, &format!("{mode:?}"));
        workspace.update(|workspace, window, cx| {
            assert_eq!(
                workspace.tabs[0].right_view_with_focus(window, cx),
                Some(mode)
            );
        });
    }
}

fn assert_palette_toggles(workspace: &mut ViewTest<Workspace>, from: &str) {
    settle(workspace);
    press(workspace, "secondary-shift-p");
    assert!(
        palette_open(workspace),
        "the palette did not open from {from}"
    );
    press(workspace, "escape");
    assert!(
        !palette_open(workspace),
        "the palette did not close over {from}"
    );
}

/// Behind the stash dialog, a shortcut could bring another repository forward
/// and stash that one's changes.
#[test]
fn the_stash_dialog_stashes_where_it_was_opened() {
    let repos = [TempRepo::with_commits(1), TempRepo::with_commits(1)];
    let mut workspace = open(&[&repos[0], &repos[1]]);
    workspace.update(|workspace, _, cx| {
        assert_eq!(workspace.active_tab, 1);
        workspace.open_stash_save_dialog(cx);
        assert!(workspace.any_overlay_active(cx));
        workspace.set_active_tab(0, cx);
        let (project, path) = workspace.dialogs.stash_target.clone().unwrap();
        assert_eq!(project.upgrade().as_ref(), Some(&workspace.tabs[1].project));
        assert_eq!(path, workspace.tabs[1].project.read(cx).repo_path());
    });
}

fn project(workspace: &ViewTest<Workspace>) -> Entity<GitProject> {
    workspace.read(|workspace, _| workspace.tabs[0].project.clone())
}

/// Behind the home screen a command seemed to do nothing, or did it unseen.
#[test]
fn a_command_about_the_repository_leaves_the_home_screen() {
    let repo = TempRepo::with_commits(1);
    let mut workspace = open(&[&repo]);
    workspace.update(|workspace, _, cx| {
        workspace.show_home(cx);
        workspace.execute_command(CommandId::Shortcuts, cx);
        assert!(workspace.home_shown());
        workspace.execute_command(CommandId::ToggleStashes, cx);
        assert!(!workspace.home_shown());

        workspace.show_home(cx);
        workspace.execute_command(CommandId::CloseTab, cx);
        assert!(!workspace.home_shown());
        assert_eq!(workspace.tabs.len(), 1, "the tab was not on screen");
    });
}

#[test]
fn a_right_column_view_comes_back_with_the_column() {
    let repo = TempRepo::with_commits(1);
    let mut workspace = open(&[&repo]);
    workspace.update(|workspace, _, cx| {
        let view = |workspace: &Workspace| {
            (
                workspace.layout.visibility.right_panel_hidden,
                workspace.tabs[0].right_panel_mode,
            )
        };
        workspace.toggle_right_panel(cx);
        workspace.execute_command(CommandId::ToggleStashes, cx);
        assert_eq!(view(workspace), (false, RightPanelMode::Stashes));
        // Hidden again with the same view: shown, not switched away from.
        workspace.toggle_right_panel(cx);
        workspace.execute_command(CommandId::ToggleStashes, cx);
        assert_eq!(view(workspace), (false, RightPanelMode::Stashes));
        workspace.execute_command(CommandId::ToggleStashes, cx);
        assert_eq!(view(workspace), (false, RightPanelMode::Details));
    });
}

/// A drive that was not connected used to cost the workspace its repositories.
#[test]
fn a_missing_repository_stays_in_its_workspace() {
    let repos = [TempRepo::with_commits(1), TempRepo::with_commits(1)];
    let missing = repos[0].path().with_file_name("not-connected");
    let paths = vec![
        repos[0].path().to_path_buf(),
        missing,
        repos[1].path().to_path_buf(),
    ];
    let saved = |cx: &gpui::App| {
        cx.global::<rgitui_settings::SettingsState>()
            .most_recent_workspace()
            .cloned()
            .unwrap()
    };
    let mut workspace = open(&[]);
    workspace.update(|workspace, _, cx| {
        let settings = cx.global_mut::<rgitui_settings::SettingsState>();
        settings.save_workspace_snapshot(None, paths.clone(), 2, Default::default());
        let snapshot = saved(cx);
        workspace.restore_workspace_snapshot(snapshot, cx).unwrap();
        assert_eq!(workspace.tabs.len(), 2);
        assert_eq!(workspace.active_tab, 1, "found by path, not by position");
        assert_eq!(saved(cx).repos, paths);
        assert_eq!(saved(cx).active_repo_index, 2);

        workspace.close_tab(0, cx);
        let after = saved(cx);
        assert_eq!(after.repos.len(), 2);
        assert!(after.repos.contains(&paths[1]));
        assert_eq!(after.repos[after.active_repo_index], paths[2]);
    });
}

/// What the failure banner is about, and how many toasts are up for failures.
fn failures(workspace: &ViewTest<Workspace>) -> (Option<Option<OperationFailure>>, usize) {
    workspace.read(|workspace, _| {
        let operations = &workspace.tabs[0].operations;
        (
            operations
                .last_failed_git_operation
                .as_ref()
                .map(|failed| failed.failure.clone()),
            operations.failure_toasts.len(),
        )
    })
}

/// Stopping on a conflict is said once, by the banner that has Continue and
/// Abort, and what went wrong on the way goes once the revert is over.
#[test]
fn a_revert_that_stops_is_not_a_failure_and_leaves_nothing_behind() {
    let repo = TempRepo::init();
    repo.commit_file("file.txt", "one\n", "one");
    let reverted = repo.commit_file("file.txt", "two\n", "two");
    repo.commit_file("file.txt", "three\n", "three");
    let mut workspace = open(&[&repo]);
    let project = project(&workspace);

    workspace.update(|_, _, cx| {
        project.update(cx, |project, cx| {
            project.revert_commit_at(reverted, repo.path(), cx).detach()
        });
    });
    settle(&mut workspace);
    assert_eq!(failures(&workspace), (None, 0));
    workspace.read(|workspace, cx| {
        assert!(!project.read(cx).repo_state().is_clean());
        assert!(!workspace.status_message.as_ref().unwrap().is_error);
    });

    // Continuing with the conflict still there does fail.
    workspace.update(|_, _, cx| {
        project.update(cx, |project, cx| {
            project.continue_operation_at(repo.path(), cx).detach()
        });
    });
    settle(&mut workspace);
    assert_eq!(failures(&workspace), (Some(None), 0));
    workspace.read(|workspace, _| {
        assert!(workspace.status_message.as_ref().unwrap().is_error);
    });

    // Concluding it with a plain commit settles no revert, but ends it.
    repo.write_file("file.txt", "resolved\n");
    repo.stage("file.txt");
    repo.commit("resolved");
    repo.repo().cleanup_state().unwrap();
    workspace.update(|_, _, cx| {
        project.update(cx, |project, cx| project.refresh(cx).detach());
    });
    settle(&mut workspace);
    assert_eq!(failures(&workspace), (None, 0));
    drop(project);
}

/// A changed file's blame and history open from the sidebar, over the diff that
/// would otherwise be shown.
#[test]
fn a_changed_file_opens_straight_to_its_blame_or_history() {
    let repo = TempRepo::init();
    repo.commit_file("file.txt", "one\n", "one");
    repo.write_file("file.txt", "two\n");
    let mut workspace = open(&[&repo]);
    for (event, mode) in [
        (
            crate::SidebarEvent::ShowFileBlame {
                path: "file.txt".into(),
                staged: false,
            },
            BottomPanelMode::Blame,
        ),
        (
            crate::SidebarEvent::ShowFileHistory {
                path: "file.txt".into(),
                staged: false,
            },
            BottomPanelMode::FileHistory,
        ),
    ] {
        let sidebar = workspace.read(|workspace, _| workspace.tabs[0].sidebar.clone());
        workspace.update(|_, _, cx| sidebar.update(cx, |_, cx| cx.emit(event)));
        settle(&mut workspace);
        workspace.read(|workspace, cx| {
            let tab = &workspace.tabs[0];
            assert_eq!(tab.bottom_panel_mode, mode);
            assert_eq!(tab.diff_viewer.read(cx).file_path(), Some("file.txt"));
        });
    }
}

/// Discarding a folder asks first, and says when files will be deleted.
#[test]
fn discarding_a_folder_asks_first_and_then_discards_all_of_it() {
    let repo = TempRepo::init();
    repo.commit_file("src/a.txt", "one\n", "one");
    repo.write_file("src/a.txt", "two\n");
    repo.write_file("src/new.txt", "new\n");
    let mut workspace = open(&[&repo]);
    let sidebar = workspace.read(|workspace, _| workspace.tabs[0].sidebar.clone());
    workspace.update(|_, _, cx| {
        sidebar.update(cx, |_, cx| {
            cx.emit(crate::SidebarEvent::DiscardFiles {
                folder: "src".into(),
                paths: vec!["src/a.txt".into(), "src/new.txt".into()],
            })
        })
    });
    settle(&mut workspace);
    assert!(dialog_open(&workspace));
    assert!(repo.path().join("src/new.txt").exists());

    press(&mut workspace, "enter");
    let kept = std::fs::read_to_string(repo.path().join("src/a.txt")).unwrap();
    assert_eq!(kept.trim_end(), "one");
    assert!(!repo.path().join("src/new.txt").exists());
}
