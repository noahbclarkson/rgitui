//! The file on screen in the diff pane: which list it was opened from, what a
//! refresh of the repository means for it, and which file of a commit to show
//! when a commit is opened for one of its files.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{Context, Entity};
use rgitui_diff::{DiffSource, DiffViewer, NothingLeft};
use rgitui_git::{CommitDiff, FileChangeKind, FileDiff, GitProject, WorkingTreeStatus};
use rgitui_i18n::t;

use super::{BottomPanelMode, Workspace};
use crate::DetailPanel;

/// The list of changes a file was opened from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeList {
    Staged,
    Unstaged,
    Conflicts,
}

impl ChangeList {
    pub(super) fn working_tree(staged: bool) -> Self {
        if staged {
            Self::Staged
        } else {
            Self::Unstaged
        }
    }

    /// Whether `path` is in this list in `status`.
    fn lists(self, status: &WorkingTreeStatus, path: &Path) -> bool {
        match self {
            Self::Staged => status.staged.iter().any(|file| file.path == path),
            Self::Unstaged => status.unstaged.iter().any(|file| file.path == path),
            Self::Conflicts => status
                .unstaged
                .iter()
                .any(|file| file.path == path && file.kind == FileChangeKind::Conflicted),
        }
    }
}

/// A file on screen that was in a list of changes when last looked at.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ShownChange {
    path: PathBuf,
    list: ChangeList,
    /// The files of that list in the order the sidebar shows them, for finding
    /// the one that follows once this one is gone.
    neighbours: Vec<PathBuf>,
}

/// The file of `neighbours` to show after `path`: the first one below it that
/// is still listed, else the nearest one above.
fn next_listed<'a>(
    neighbours: &'a [PathBuf],
    path: &Path,
    listed: impl Fn(&Path) -> bool,
) -> Option<&'a Path> {
    let at = neighbours.iter().position(|file| file == path)?;
    neighbours[at + 1..]
        .iter()
        .chain(neighbours[..at].iter().rev())
        .map(PathBuf::as_path)
        .find(|file| listed(file))
}

/// What a refresh means for the file on screen.
#[derive(Debug, PartialEq)]
enum AfterRefresh {
    /// It is still listed, or never was — one opened from a search: read it
    /// again and leave it up.
    Keep,
    /// It has left the list it was opened from.
    Left { next: Option<PathBuf> },
}

fn after_refresh(
    known: Option<&ShownChange>,
    path: &Path,
    list: ChangeList,
    status: &WorkingTreeStatus,
) -> AfterRefresh {
    if list.lists(status, path) {
        return AfterRefresh::Keep;
    }
    match known.filter(|known| known.path == path && known.list == list) {
        Some(known) => AfterRefresh::Left {
            next: next_listed(&known.neighbours, path, |file| list.lists(status, file))
                .map(Path::to_path_buf),
        },
        None => AfterRefresh::Keep,
    }
}

/// What the pane says once the last file of `list` is gone, when there is
/// something worth saying.
fn nothing_left(list: ChangeList, status: &WorkingTreeStatus) -> Option<NothingLeft> {
    match list {
        ChangeList::Unstaged if status.unstaged.is_empty() && !status.staged.is_empty() => {
            Some(NothingLeft::AllStaged)
        }
        ChangeList::Conflicts => Some(NothingLeft::AllConflictsResolved),
        _ => None,
    }
}

/// The file of `diff` to show: `wanted` if the commit changed it, under the
/// name it had before or after, or else its first.
pub(super) fn file_to_show<'a>(
    diff: &'a CommitDiff,
    wanted: Option<&Path>,
) -> Option<(usize, &'a Arc<FileDiff>)> {
    let named = wanted.and_then(|wanted| {
        diff.files
            .iter()
            .position(|file| file.path == wanted)
            .or_else(|| {
                diff.files
                    .iter()
                    .position(|file| file.old_path.as_deref() == Some(wanted))
            })
    });
    let index = named.unwrap_or(0);
    diff.files.get(index).map(|file| (index, file))
}

/// What the diff pane says when `path` cannot be shown.
pub(super) fn load_failed(
    path: impl std::fmt::Display,
    error: impl std::fmt::Display,
) -> gpui::SharedString {
    t!(
        "diff.load_failed",
        path = path.to_string(),
        error = error.to_string()
    )
}

/// The panes one tab shows a file in.
#[derive(Clone)]
pub(super) struct FilePanes {
    pub project: Entity<GitProject>,
    pub diff_viewer: Entity<DiffViewer>,
    pub detail_panel: Entity<DetailPanel>,
}

impl Workspace {
    /// Remember that the tab showing `diff_viewer` now shows `path` from
    /// `list`.
    pub(super) fn note_shown_change(
        &mut self,
        diff_viewer: &Entity<DiffViewer>,
        path: &Path,
        list: ChangeList,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.diff_viewer == *diff_viewer)
        {
            let neighbours = tab
                .sidebar
                .read(cx)
                .changes_in_order(list == ChangeList::Staged);
            tab.shown_change = Some(ShownChange {
                path: path.to_path_buf(),
                list,
                neighbours,
            });
        }
    }

    /// Show commit `oid` in the graph with `path` as the file open in the diff
    /// pane, if the commit changed it.
    pub(super) fn show_file_of_commit(
        &mut self,
        graph: &Entity<rgitui_graph::GraphView>,
        oid: git2::Oid,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.graph == *graph) {
            tab.wanted_file = Some((oid, path));
        }
        graph.update(cx, |graph, cx| graph.scroll_to_commit(oid, cx));
    }

    /// The file to open commit `oid` on, for the tab showing `graph`. Asking
    /// uses it up: the next commit selected opens on its first file.
    pub(super) fn take_wanted_file(
        &mut self,
        graph: &Entity<rgitui_graph::GraphView>,
        oid: git2::Oid,
    ) -> Option<PathBuf> {
        self.tabs
            .iter_mut()
            .find(|tab| tab.graph == *graph)
            .and_then(|tab| tab.wanted_file.take())
            .filter(|(wanted, _)| *wanted == oid)
            .map(|(_, path)| path)
    }

    /// Bring the working-tree file or conflict on screen up to date after a
    /// refresh of its repository. A file that has left the changes gives way
    /// to the next one; a commit's or a stash's diff never changes.
    pub(super) fn refresh_shown_file(&mut self, panes: &FilePanes, cx: &mut Context<Self>) {
        let FilePanes {
            project,
            diff_viewer,
            detail_panel,
        } = panes;
        let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.diff_viewer == *diff_viewer)
        else {
            return;
        };
        let checkout = tab.effective_repo_path(cx);
        let (status, _) = super::events::active_worktree_status(tab, project.read(cx));
        let conflicts_remain = status
            .unstaged
            .iter()
            .any(|file| file.kind == FileChangeKind::Conflicted);
        if !conflicts_remain {
            diff_viewer.update(cx, |viewer, _| viewer.forget_conflict_drafts());
        }

        let (path, list) = {
            let viewer = diff_viewer.read(cx);
            let Some(path) = viewer.file_path().map(PathBuf::from) else {
                return;
            };
            let list = if viewer.is_conflict_view_active() {
                ChangeList::Conflicts
            } else {
                match viewer.source() {
                    DiffSource::Worktree => ChangeList::Unstaged,
                    DiffSource::Index => ChangeList::Staged,
                    _ => return,
                }
            };
            (path, list)
        };

        match after_refresh(tab.shown_change.as_ref(), &path, list, &status) {
            AfterRefresh::Left { next } => {
                tab.shown_change = None;
                // Opening a file brings its diff to the front, which is not
                // for someone reading the blame or the history of this one.
                let next = next.filter(|_| tab.bottom_panel_mode == BottomPanelMode::Diff);
                if let Some(next) = next {
                    let staged = list == ChangeList::Staged;
                    tab.sidebar
                        .update(cx, |sidebar, cx| sidebar.open_change(&next, staged, cx));
                    return;
                }
                diff_viewer.update(cx, |viewer, cx| match nothing_left(list, &status) {
                    Some(reason) => viewer.clear_after(reason, cx),
                    None => viewer.clear(cx),
                });
                detail_panel.update(cx, |panel, cx| panel.clear(cx));
            }
            AfterRefresh::Keep if list == ChangeList::Conflicts => {}
            AfterRefresh::Keep => {
                if list.lists(&status, &path) {
                    self.note_shown_change(diff_viewer, &path, list, cx);
                }
                self.reread_shown_file(panes, checkout, path, list == ChangeList::Staged, cx);
            }
        }
    }

    /// Read the diff of `path` again and show it where it differs from the one
    /// on screen.
    fn reread_shown_file(
        &mut self,
        panes: &FilePanes,
        checkout: PathBuf,
        path: PathBuf,
        staged: bool,
        cx: &mut Context<Self>,
    ) {
        // A file or commit selected while this is read supersedes it.
        let generation = panes.diff_viewer.read(cx).generation();
        let options = super::events::diff_content_options(cx);
        let viewer = panes.diff_viewer.downgrade();
        let detail_panel = panes.detail_panel.downgrade();
        cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
            let read_path = path.clone();
            let (result, stamp) = cx
                .background_executor()
                .spawn(async move {
                    (
                        rgitui_git::compute_file_diff(&checkout, &read_path, staged, options),
                        rgitui_git::content_stamp(&checkout, &read_path, staged),
                    )
                })
                .await;
            let Ok(diff) = result else {
                return;
            };
            let shown = viewer.update(cx, |viewer, cx| {
                if viewer.generation() != generation {
                    return false;
                }
                let source = DiffSource::working_tree(staged);
                let path = path.display().to_string();
                if viewer.matches_current_diff(&path, &source, &diff) {
                    // The same lines, or the same none: an image or a binary
                    // file may have changed all the same.
                    viewer.content_stamped(stamp, cx);
                } else {
                    viewer.set_diff(diff, path, source, cx);
                    viewer.content_stamped(stamp, cx);
                }
                true
            });
            if shown.unwrap_or(false) {
                // The detail panel shows commits and stashes; it stays empty
                // beside a working-tree diff.
                detail_panel.update(cx, |panel, cx| panel.clear(cx)).ok();
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_git::FileStatus;

    fn files(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    fn status(staged: &[&str], unstaged: &[(&str, FileChangeKind)]) -> WorkingTreeStatus {
        let file = |path: &str, kind| FileStatus {
            path: path.into(),
            kind,
            old_path: None,
            additions: 1,
            deletions: 0,
        };
        WorkingTreeStatus {
            staged: staged
                .iter()
                .map(|path| file(path, FileChangeKind::Modified))
                .collect(),
            unstaged: unstaged
                .iter()
                .map(|(path, kind)| file(path, *kind))
                .collect(),
            last_modified: None,
        }
    }

    fn shown(path: &str, list: ChangeList, neighbours: &[&str]) -> ShownChange {
        ShownChange {
            path: path.into(),
            list,
            neighbours: files(neighbours),
        }
    }

    const MODIFIED: FileChangeKind = FileChangeKind::Modified;

    #[test]
    fn a_file_still_among_the_changes_stays_open() {
        let known = shown("logo.png", ChangeList::Unstaged, &["logo.png"]);
        assert_eq!(
            after_refresh(
                Some(&known),
                Path::new("logo.png"),
                ChangeList::Unstaged,
                &status(&[], &[("logo.png", MODIFIED)]),
            ),
            AfterRefresh::Keep
        );
    }

    #[test]
    fn a_file_that_was_never_a_change_stays_open() {
        assert_eq!(
            after_refresh(
                None,
                Path::new("src/unchanged.rs"),
                ChangeList::Unstaged,
                &status(&[], &[("a.rs", MODIFIED)]),
            ),
            AfterRefresh::Keep
        );
    }

    #[test]
    fn staging_a_file_opens_the_one_below_it_and_then_the_one_above() {
        let known = shown("b.rs", ChangeList::Unstaged, &["a.rs", "b.rs", "c.rs"]);
        let next = |unstaged: &[(&str, FileChangeKind)]| {
            after_refresh(
                Some(&known),
                Path::new("b.rs"),
                ChangeList::Unstaged,
                &status(&["b.rs"], unstaged),
            )
        };
        let left = |next: Option<&str>| AfterRefresh::Left {
            next: next.map(PathBuf::from),
        };
        assert_eq!(
            next(&[("a.rs", MODIFIED), ("c.rs", MODIFIED)]),
            left(Some("c.rs"))
        );
        assert_eq!(next(&[("a.rs", MODIFIED)]), left(Some("a.rs")));
        assert_eq!(next(&[]), left(None));
    }

    #[test]
    fn a_resolved_conflict_leads_to_the_next_conflict_and_not_to_a_change() {
        let known = shown("a.rs", ChangeList::Conflicts, &["a.rs", "b.rs", "c.rs"]);
        let after = |unstaged: &[(&str, FileChangeKind)]| {
            after_refresh(
                Some(&known),
                Path::new("a.rs"),
                ChangeList::Conflicts,
                &status(&["a.rs"], unstaged),
            )
        };
        assert_eq!(
            after(&[("b.rs", MODIFIED), ("c.rs", FileChangeKind::Conflicted)]),
            AfterRefresh::Left {
                next: Some("c.rs".into())
            }
        );
        assert_eq!(
            after(&[("b.rs", MODIFIED)]),
            AfterRefresh::Left { next: None }
        );
    }

    #[test]
    fn an_empty_list_says_why_only_when_something_was_finished() {
        assert_eq!(
            nothing_left(ChangeList::Unstaged, &status(&["a.rs"], &[])),
            Some(NothingLeft::AllStaged)
        );
        // Committed or discarded: nothing was staged.
        assert_eq!(nothing_left(ChangeList::Unstaged, &status(&[], &[])), None);
        assert_eq!(nothing_left(ChangeList::Staged, &status(&[], &[])), None);
        assert_eq!(
            nothing_left(ChangeList::Conflicts, &status(&["a.rs"], &[])),
            Some(NothingLeft::AllConflictsResolved)
        );
    }

    #[test]
    fn a_commit_opens_on_the_file_asked_for() {
        let file = |path: &str, old: Option<&str>| {
            Arc::new(FileDiff {
                path: path.into(),
                old_path: old.map(PathBuf::from),
                hunks: Vec::new(),
                additions: 0,
                deletions: 0,
                kind: MODIFIED,
                against_first_parent: false,
            })
        };
        let diff = CommitDiff {
            files: vec![file("a.rs", None), file("new.rs", Some("old.rs"))],
            total_additions: 0,
            total_deletions: 0,
        };
        let shown =
            |wanted: Option<&str>| file_to_show(&diff, wanted.map(Path::new)).map(|(ix, _)| ix);
        assert_eq!(shown(Some("new.rs")), Some(1));
        assert_eq!(shown(Some("old.rs")), Some(1), "under its earlier name");
        assert_eq!(shown(Some("gone.rs")), Some(0));
        assert_eq!(shown(None), Some(0));
    }
}
