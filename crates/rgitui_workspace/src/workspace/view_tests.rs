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

/// Without changes the dialog could only fail once it was filled in.
#[test]
fn stashing_a_clean_checkout_opens_no_dialog() {
    let repo = TempRepo::with_commits(1);
    let mut workspace = open(&[&repo]);
    let project = project(&workspace);
    workspace.app().update(|cx| {
        project.update(cx, |project, cx| project.refresh(cx).detach());
    });
    settle(&mut workspace);
    workspace.update(|workspace, _, cx| {
        assert!(workspace.tabs[0].project.read(cx).has_loaded());
        workspace.open_stash_save_dialog(cx);
        assert!(!workspace.any_overlay_active(cx));
        assert!(workspace.dialogs.stash_target.is_none());
    });
}

#[test]
fn closing_the_other_tabs_keeps_the_one_asked_from() {
    let repos = [
        TempRepo::with_commits(1),
        TempRepo::with_commits(1),
        TempRepo::with_commits(1),
    ];
    let mut workspace = open(&[&repos[0], &repos[1], &repos[2]]);
    workspace.update(|workspace, _, cx| {
        let kept = workspace.tabs[1].project.entity_id();
        workspace.close_other_tabs(1, cx);
        assert_eq!(workspace.tabs.len(), 1);
        assert_eq!(workspace.tabs[0].project.entity_id(), kept);
        assert_eq!(workspace.active_tab, 0);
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
    // As git spells them: a temporary folder can be behind a symbolic link or a
    // short Windows name.
    let resolved = |repo: &TempRepo| repo.repo().workdir().unwrap().to_path_buf();
    let paths = vec![resolved(&repos[0]), missing, resolved(&repos[1])];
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
        assert_eq!(workspace.active_tab, 1, "the missing one has no tab");
        assert_eq!(saved(cx).repos, paths);
        assert_eq!(saved(cx).active_repo_index, 2);

        workspace.close_tab(0, cx);
        let after = saved(cx);
        assert_eq!(after.repos.len(), 2);
        assert!(after.repos.contains(&paths[1]));
        assert_eq!(after.repos[after.active_repo_index], paths[2]);
    });
}

/// Git reports the folder behind a link, not the link.
#[cfg(unix)]
#[test]
fn a_repository_behind_a_link_is_the_same_repository() {
    let repos = [TempRepo::with_commits(1), TempRepo::with_commits(1)];
    let link = repos[0].path().join("link");
    std::os::unix::fs::symlink(repos[1].path(), &link).unwrap();

    let mut workspace = open(&[]);
    workspace.update(|workspace, _, cx| {
        let settings = cx.global_mut::<rgitui_settings::SettingsState>();
        let paths = vec![repos[0].path().to_path_buf(), link.clone()];
        settings.save_workspace_snapshot(None, paths, 1, Default::default());
        let snapshot = settings.most_recent_workspace().cloned().unwrap();
        workspace.restore_workspace_snapshot(snapshot, cx).unwrap();
        assert_eq!((workspace.tabs.len(), workspace.active_tab), (2, 1));

        workspace.set_active_tab(0, cx);
        workspace.open_repo(link, cx).unwrap();
        assert_eq!((workspace.tabs.len(), workspace.active_tab), (2, 1));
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

/// The file in the diff pane and where it is from.
fn shown_file(workspace: &ViewTest<Workspace>) -> Option<(String, rgitui_diff::DiffSource)> {
    workspace.read(|workspace, cx| {
        let viewer = workspace.tabs[0].diff_viewer.read(cx);
        let path = viewer.file_path()?.to_string();
        Some((path, viewer.source().clone()))
    })
}

/// `repo` in a tab with everything read, as the app opens one.
fn open_loaded(repo: &TempRepo) -> ViewTest<Workspace> {
    let mut workspace = open(&[repo]);
    refresh(&mut workspace);
    workspace
}

fn refresh(workspace: &mut ViewTest<Workspace>) {
    let project = project(workspace);
    workspace.update(|_, _, cx| {
        project.update(cx, |project, cx| project.refresh(cx).detach());
    });
    settle(workspace);
}

fn open_change(workspace: &mut ViewTest<Workspace>, path: &str) {
    workspace.update(|workspace, _, cx| {
        workspace.tabs[0]
            .sidebar
            .update(cx, |sidebar, cx| sidebar.select_file(path, false, cx));
    });
    settle(workspace);
}

/// Every refresh used to close an image, a binary file and a file opened from
/// a search, since none of them has lines that differ.
#[test]
fn a_refresh_keeps_a_file_without_changed_lines_open() {
    let repo = TempRepo::init();
    repo.write_file_bytes("logo.png", b"\x89PNG\0one");
    repo.stage("logo.png");
    repo.commit_file("plain.txt", "one\n", "one");
    repo.write_file_bytes("logo.png", b"\x89PNG\0two");
    let mut workspace = open_loaded(&repo);

    open_change(&mut workspace, "logo.png");
    repo.write_file("other.txt", "new\n");
    refresh(&mut workspace);
    let worktree = rgitui_diff::DiffSource::Worktree;
    assert_eq!(
        shown_file(&workspace),
        Some(("logo.png".into(), worktree.clone()))
    );

    let search = workspace.read(|workspace, _| workspace.tabs[0].global_search_view.clone());
    workspace.update(|_, _, cx| {
        search.update(cx, |_, cx| {
            cx.emit(crate::GlobalSearchViewEvent::ResultSelected {
                path: "plain.txt".into(),
                line_number: 1,
            })
        });
    });
    settle(&mut workspace);
    repo.write_file("other.txt", "newer\n");
    refresh(&mut workspace);
    assert_eq!(shown_file(&workspace), Some(("plain.txt".into(), worktree)));
}

/// Staging the file on screen used to leave an empty pane and the reader to
/// find the next file.
#[test]
fn staging_the_file_on_screen_opens_the_next_one() {
    let repo = TempRepo::init();
    for name in ["a.txt", "b.txt", "c.txt"] {
        repo.commit_file(name, "one\n", name);
        repo.write_file(name, "two\n");
    }
    let mut workspace = open_loaded(&repo);
    open_change(&mut workspace, "b.txt");
    for (stage, then) in [
        ("b.txt", Some("c.txt")),
        ("c.txt", Some("a.txt")),
        ("a.txt", None),
    ] {
        repo.stage(stage);
        refresh(&mut workspace);
        assert_eq!(
            shown_file(&workspace).map(|(path, _)| path).as_deref(),
            then,
            "after staging {stage}"
        );
    }
}

/// Opening a commit from a file's history or blame used to show whichever file
/// came first in it.
#[test]
fn a_commit_opened_from_a_files_history_shows_that_file() {
    let repo = TempRepo::init();
    repo.write_file("a.txt", "one\n");
    repo.stage("a.txt");
    let first = repo.commit_file("z.txt", "one\n", "both");
    repo.commit_file("z.txt", "two\n", "z only");
    let mut workspace = open_loaded(&repo);

    let history = workspace.read(|workspace, _| workspace.tabs[0].file_history_view.clone());
    workspace.update(|_, _, cx| {
        history.update(cx, |_, cx| {
            cx.emit(crate::FileHistoryViewEvent::CommitSelected {
                oid: first,
                path: "z.txt".into(),
            })
        });
    });
    settle(&mut workspace);
    let source = rgitui_diff::DiffSource::Commit(first.to_string());
    assert_eq!(shown_file(&workspace), Some(("z.txt".into(), source)));

    // The next commit picked in the graph opens on its first file again.
    workspace.update(|workspace, _, cx| {
        workspace.tabs[0]
            .graph
            .update(cx, |graph, cx| graph.scroll_to_commit(first, cx));
    });
    settle(&mut workspace);
    assert_eq!(
        shown_file(&workspace).map(|(path, _)| path).as_deref(),
        Some("a.txt")
    );
}

/// "No matches" used to show while the query was still being typed, for the
/// query before it.
#[test]
fn a_search_runs_once_typing_stops() {
    let repo = TempRepo::init();
    repo.commit_file("a.txt", "Needle\nhay\n", "one");
    repo.write_file("new.txt", "needle in a new file\n");
    let mut workspace = open_loaded(&repo);
    let search = workspace.read(|workspace, _| workspace.tabs[0].global_search_view.clone());
    workspace.update(|workspace, window, cx| {
        workspace.tabs[0].bottom_panel_mode = BottomPanelMode::GlobalSearch;
        search.update(cx, |search, cx| search.show(window, cx));
    });
    settle(&mut workspace);
    workspace.simulate_input("needle");
    settle(&mut workspace);
    workspace.update(|_, _, cx| assert_eq!(search.read(cx).result_count(), 0));
    workspace
        .app()
        .advance_clock(std::time::Duration::from_millis(300));
    settle(&mut workspace);
    workspace.update(|_, _, cx| assert_eq!(search.read(cx).result_count(), 2));
}
