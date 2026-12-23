use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{Context, Entity, Task};
use rgitui_git::{
    GitProject, HeadMove, HeadPosition, HeadRestore, ResetMode, Reversal, UndoneCommit,
};
use rgitui_i18n::{msg, t, Message};

use crate::ToastKind;

use super::Workspace;

/// Maximum number of undo entries to keep in history.
const MAX_UNDO_HISTORY: usize = 20;

/// How long an entry can be undone. Long is safe because every reversal checks
/// that the repository, or the files, are still as the operation left them.
const UNDO_EXPIRY: Duration = Duration::from_secs(600);

/// A commit id cut to the seven characters labels show.
pub(super) fn short_oid(oid: git2::Oid) -> String {
    format!("{oid:.7}")
}

/// An undoable operation with the data needed to reverse it.
#[derive(Debug, Clone)]
pub struct UndoEntry {
    /// Assigned by [`UndoStack::push`].
    id: u64,
    /// What the action did, translated when a toast shows it.
    pub label: Message,
    pub action: UndoAction,
    pub created_at: Instant,
    /// Repository the action was performed on (the active tab's repo at push
    /// time). `execute_undo` routes the reversal back to the tab matching this
    /// path so undo can never run against whichever tab happens to be active.
    pub repo_path: PathBuf,
    /// Effective worktree the action targeted (the inspected worktree, or the
    /// repo path when none).
    pub worktree_path: PathBuf,
    /// The toast whose button undoes this. It goes once this is undone some
    /// other way.
    toast: Option<usize>,
}

/// The specific reversal strategy for each operation type.
#[derive(Debug, Clone)]
pub enum UndoAction {
    /// Undo a git operation, provided nothing has moved on since.
    Reverse(Reversal),
    /// Undo an apply/revert of diff content: write the files back byte for byte.
    ///
    /// The bytes travel with the entry because the forward operation may have gone
    /// through a three-way merge, and a reverse patch would then not restore the
    /// working tree exactly. `before: None` means the file did not exist, so
    /// undoing deletes it; `expected_after` protects later user edits.
    RestoreWorktreeFiles {
        snapshots: Vec<rgitui_git::WorktreeFileSnapshot>,
    },
}

impl UndoEntry {
    fn for_paths(
        label: Message,
        action: UndoAction,
        repo_path: PathBuf,
        worktree_path: PathBuf,
    ) -> Self {
        Self {
            id: 0,
            label,
            action,
            created_at: Instant::now(),
            repo_path,
            worktree_path,
            toast: None,
        }
    }

    pub fn is_expired(&self) -> bool {
        self.created_at.elapsed() > UNDO_EXPIRY
    }

    #[cfg(test)]
    pub(crate) fn expired_entry(label: &str, action: UndoAction) -> Self {
        UndoEntry {
            // subtract enough time to make it expired
            created_at: Instant::now()
                .checked_sub(UNDO_EXPIRY + Duration::from_secs(2))
                .unwrap_or(Instant::now()),
            ..UndoEntry::for_paths(
                Message::verbatim(label.to_string()),
                action,
                PathBuf::new(),
                PathBuf::new(),
            )
        }
    }
}

/// Pure undo/redo stack — no GPUI context, fully unit-testable.
///
/// `Workspace` owns one of these; the GPUI-aware methods on `Workspace`
/// delegate to it for all stack mutations and simply call `cx.notify()`
/// and show toasts on top.
#[derive(Debug, Default)]
pub struct UndoStack {
    entries: Vec<UndoEntry>,
    next_id: u64,
    /// An undo is running. A second one waits for its outcome: what comes next
    /// depends on whether it worked.
    undoing: bool,
}

impl UndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    /// Push an entry, capping at `MAX_UNDO_HISTORY`. Returns the id that
    /// [`Self::take`] finds it by.
    pub fn push(&mut self, mut entry: UndoEntry) -> u64 {
        entry.id = self.next_id;
        self.next_id += 1;
        let id = entry.id;
        self.entries.push(entry);
        if self.entries.len() > MAX_UNDO_HISTORY {
            self.entries.remove(0);
        }
        id
    }

    fn set_toast(&mut self, id: u64, toast: usize) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) {
            entry.toast = Some(toast);
        }
    }

    /// Put back an entry whose undo did not happen, where it was.
    fn put_back(&mut self, entry: UndoEntry) {
        let at = self.entries.partition_point(|other| other.id < entry.id);
        self.entries.insert(at, entry);
    }

    /// Pop the most-recent non-expired entry (purges expired ones first).
    /// Returns `None` when the stack is empty or all entries have expired.
    pub fn pop(&mut self) -> Option<UndoEntry> {
        self.purge_expired();
        self.entries.pop()
    }

    /// Take the entry with `id` out of the stack, unless it is gone or expired.
    fn take(&mut self, id: u64) -> Option<UndoEntry> {
        self.purge_expired();
        let index = self.entries.iter().position(|entry| entry.id == id)?;
        Some(self.entries.remove(index))
    }

    /// The entry [`Self::pop`] would return.
    pub fn latest(&self) -> Option<&UndoEntry> {
        self.entries.iter().rev().find(|entry| !entry.is_expired())
    }

    /// Number of non-expired entries remaining.
    pub fn count(&self) -> usize {
        self.entries.iter().filter(|e| !e.is_expired()).count()
    }

    /// Remove entries that have passed their TTL.
    pub fn purge_expired(&mut self) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| !e.is_expired());
        before - self.entries.len()
    }
}

// ── Workspace glue ────────────────────────────────────────────────────────────

impl Workspace {
    /// Record how to undo an operation of `project` that succeeded, and offer
    /// it on the toast that says so. Called once the operation is over: an
    /// entry for one that failed would undo something else.
    pub(super) fn push_undo(
        &mut self,
        project: &Entity<GitProject>,
        label: Message,
        reversal: Reversal,
        worktree_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let repo_path = project.read(cx).repo_path().to_path_buf();
        self.push_undo_for_paths(
            label,
            UndoAction::Reverse(reversal),
            repo_path,
            worktree_path,
            cx,
        );
    }

    /// Push an undo entry stamped with paths captured by the operation itself.
    /// Asynchronous completions must use this instead of consulting the active
    /// tab, which may have changed while the filesystem work was running.
    pub fn push_undo_for_paths(
        &mut self,
        label: Message,
        action: UndoAction,
        repo_path: PathBuf,
        worktree_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        // The operation has just announced its success. The same words with a
        // button take that toast's place.
        let done = self
            .operations
            .last_success
            .take()
            .filter(|(repo, _)| *repo == repo_path)
            .map_or_else(|| label.clone(), |(_, done)| done);
        let id = self.undo_stack.push(UndoEntry::for_paths(
            label,
            action,
            repo_path,
            worktree_path,
        ));
        let workspace = cx.weak_entity();
        let toast = self.show_toast_with_action(
            done.translated(),
            ToastKind::Success,
            t!("common.undo"),
            move |_, _, cx| {
                workspace
                    .update(cx, |this, cx| this.undo_by_id(id, cx))
                    .ok();
            },
            cx,
        );
        self.undo_stack.set_toast(id, toast);
        self.schedule_undo_expiry(cx);
        self.update_command_context(cx);
        cx.notify();
    }

    /// Record an undo for `task` once it succeeds, if `undo` finds one in what
    /// it returned.
    pub(super) fn push_undo_after<T: 'static>(
        &mut self,
        project: &Entity<GitProject>,
        worktree_path: PathBuf,
        task: Task<anyhow::Result<T>>,
        undo: impl FnOnce(T) -> Option<(Message, Reversal)> + 'static,
        cx: &mut Context<Self>,
    ) {
        let project = project.clone();
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            // A failure is reported by the operation itself.
            let Ok(outcome) = task.await else {
                return;
            };
            if let Some((label, reversal)) = undo(outcome) {
                this.update(cx, |this, cx| {
                    this.push_undo(&project, label, reversal, worktree_path, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    /// Record an undo for an operation that took HEAD of `worktree_path` from
    /// `before` to where it is now. `label` is given the commit it made.
    pub(super) fn push_head_undo(
        &mut self,
        project: &Entity<GitProject>,
        before: Option<HeadPosition>,
        worktree_path: &Path,
        restore: HeadRestore,
        label: impl FnOnce(git2::Oid) -> Message,
        cx: &mut Context<Self>,
    ) {
        let after = project.read(cx).head_position_at(worktree_path);
        let head_move = before
            .zip(after)
            .and_then(|(before, after)| HeadMove::between(&before, after, restore));
        if let Some(head_move) = head_move {
            let label = label(head_move.after.oid);
            self.push_undo(
                project,
                label,
                Reversal::MoveHead(head_move),
                worktree_path.to_path_buf(),
                cx,
            );
        }
    }

    /// Start an operation on the checkout in view that adds a commit, and once
    /// it succeeds record how to take that commit back.
    fn run_with_head_undo(
        &mut self,
        project: &Entity<GitProject>,
        label: Message,
        start: impl FnOnce(&mut GitProject, &Path, &mut Context<GitProject>) -> Task<anyhow::Result<()>>,
        cx: &mut Context<Self>,
    ) {
        let worktree_path = self.effective_worktree_path(cx);
        // Read from the checkout the operation is about to change: the
        // repository-wide log's HEAD row is the main checkout's branch.
        let before = project.read(cx).head_position_at(&worktree_path);
        let task = project.update(cx, |proj, cx| start(proj, &worktree_path, cx));
        let project = project.clone();
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            if task.await.is_err() {
                return;
            }
            this.update(cx, |this, cx| {
                this.push_head_undo(
                    &project,
                    before,
                    &worktree_path,
                    HeadRestore::Files,
                    |_| label,
                    cx,
                )
            })
            .ok();
        })
        .detach();
    }

    /// Cherry-pick `oid` onto the checkout in view.
    pub(super) fn cherry_pick(
        &mut self,
        project: &Entity<GitProject>,
        oid: git2::Oid,
        cx: &mut Context<Self>,
    ) {
        self.run_with_head_undo(
            project,
            msg!("workspace.undo.label.cherry_pick", commit = short_oid(oid)),
            |proj, worktree_path, cx| proj.cherry_pick_at(oid, worktree_path, cx),
            cx,
        );
    }

    /// Revert `oid` in the checkout in view.
    pub(super) fn revert(
        &mut self,
        project: &Entity<GitProject>,
        oid: git2::Oid,
        cx: &mut Context<Self>,
    ) {
        self.run_with_head_undo(
            project,
            msg!("workspace.undo.label.revert", commit = short_oid(oid)),
            |proj, worktree_path, cx| proj.revert_commit_at(oid, worktree_path, cx),
            cx,
        );
    }

    /// Merge `branch` into the checkout in view.
    pub(super) fn merge(
        &mut self,
        project: &Entity<GitProject>,
        branch: String,
        cx: &mut Context<Self>,
    ) {
        self.run_with_head_undo(
            project,
            msg!("workspace.undo.label.merge", branch = &branch),
            move |proj, worktree_path, cx| proj.merge_branch_at(&branch, worktree_path, cx),
            cx,
        );
    }

    /// Reset the checkout in view to `target`: a commit id, or `HEAD`.
    pub(super) fn reset(
        &mut self,
        project: &Entity<GitProject>,
        mode: ResetMode,
        target: &str,
        cx: &mut Context<Self>,
    ) {
        let worktree_path = self.effective_worktree_path(cx);
        let oid = git2::Oid::from_str(target).ok();
        let label = msg!(
            "workspace.undo.label.reset",
            commit = oid.map_or_else(|| target.to_string(), short_oid)
        );
        let task = project.update(cx, |proj, cx| proj.reset_at(mode, oid, &worktree_path, cx));
        self.push_undo_after(
            project,
            worktree_path,
            task,
            |reversal| Some((label, reversal?)),
            cx,
        );
    }

    /// Get the number of available undo entries.
    pub fn undo_count(&self) -> usize {
        self.undo_stack.count()
    }

    /// Execute the most recent undo operation, if any.
    pub fn execute_undo(&mut self, cx: &mut Context<Self>) {
        if self.undo_stack.undoing {
            return;
        }
        match self.undo_stack.pop() {
            Some(entry) => self.undo_entry(entry, cx),
            None => self.show_toast(t!("workspace.undo.nothing"), ToastKind::Info, cx),
        }
    }

    /// Undo one entry in particular, from the toast that offered it.
    fn undo_by_id(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.undo_stack.undoing {
            return;
        }
        match self.undo_stack.take(id) {
            Some(entry) => self.undo_entry(entry, cx),
            None => self.show_toast(t!("workspace.undo.nothing"), ToastKind::Info, cx),
        }
    }

    /// Undo `undo`. The operation reports how it went when it is over.
    fn undo_entry(&mut self, undo: UndoEntry, cx: &mut Context<Self>) {
        if let Some(toast) = undo.toast {
            self.toast_layer
                .update(cx, |layer, cx| layer.dismiss_toast(toast, cx));
        }
        // Route the reversal to the tab whose repository the action was performed
        // on — NOT whichever tab is active now. Undoing against a different repo
        // (recreating a branch, resetting to a foreign OID) is data loss. Repo
        // paths are normalized at open time, so an exact match against the
        // stamped path is reliable; if that tab has since been closed, refuse
        // with a toast rather than touching the wrong repository.
        let Some(tab_index) = self
            .tabs
            .iter()
            .position(|t| t.project.read(cx).repo_path() == undo.repo_path)
        else {
            self.show_toast(
                t!(
                    "workspace.undo.repository_closed",
                    label = undo.label.translated()
                ),
                ToastKind::Error,
                cx,
            );
            self.update_command_context(cx);
            return;
        };
        // Surface the result in the tab it applies to.
        self.set_active_tab(tab_index, cx);
        let project = self.tabs[tab_index].project.clone();

        let reversal = match undo.action.clone() {
            UndoAction::Reverse(reversal) => reversal,
            UndoAction::RestoreWorktreeFiles { snapshots } => {
                project.update(cx, |proj, cx| {
                    proj.restore_worktree_files_at(snapshots, &undo.worktree_path, cx)
                        .detach();
                });
                self.update_command_context(cx);
                return;
            }
        };
        let commit_panel = self.tabs[tab_index].commit_panel.downgrade();
        let from_panel = match &reversal {
            Reversal::MoveHead(head_move) if head_move.restore == HeadRestore::Commit => {
                Some(head_move.clone())
            }
            _ => None,
        };
        let task = project.update(cx, |proj, cx| {
            proj.reverse_at(
                reversal,
                undo.label.clone(),
                msg!("workspace.undo.done", label = &undo.label),
                &undo.worktree_path,
                cx,
            )
        });
        self.undo_stack.undoing = true;
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let result = task.await;
            if let Some(head_move) = from_panel.filter(|_| result.is_ok()) {
                let path = undo.worktree_path.clone();
                let commit = cx
                    .background_executor()
                    .spawn(async move { UndoneCommit::read(&path, &head_move) })
                    .await;
                if let Some(commit) = commit {
                    commit_panel
                        .update(cx, |panel, cx| {
                            panel.restore_undone_message(&undo.worktree_path, &commit, cx)
                        })
                        .ok();
                }
            }
            this.update(cx, |this, cx| {
                this.undo_stack.undoing = false;
                // Moving what is in the way and undoing again then works.
                if result.is_err_and(|failure| failure.can_retry) {
                    this.undo_stack.put_back(undo);
                }
                this.update_command_context(cx);
            })
            .ok();
        })
        .detach();
        self.update_command_context(cx);
    }

    /// Schedule periodic cleanup of expired undo entries.
    pub(super) fn schedule_undo_expiry(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            cx.background_executor()
                .timer(UNDO_EXPIRY + Duration::from_secs(1))
                .await;
            cx.update(|cx| {
                this.update(cx, |this, cx| {
                    let removed = this.undo_stack.purge_expired();
                    if removed > 0 {
                        this.update_command_context(cx);
                        cx.notify();
                    }
                })
                .ok();
            })
        })
        .detach();
    }
}

// ── Unit tests ─────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn file_state(contents: &[u8]) -> rgitui_git::WorktreeFileState {
        rgitui_git::WorktreeFileState {
            contents: contents.to_vec(),
            permissions: rgitui_git::WorktreeFilePermissions {
                readonly: false,
                #[cfg(unix)]
                mode: 0o644,
            },
        }
    }

    fn no_files() -> UndoAction {
        UndoAction::RestoreWorktreeFiles { snapshots: vec![] }
    }

    fn make_entry(label: &str) -> UndoEntry {
        UndoEntry::for_paths(
            Message::verbatim(label.to_string()),
            no_files(),
            PathBuf::new(),
            PathBuf::new(),
        )
    }

    // ── push / pop basics ─────────────────────────────────────────

    #[test]
    fn push_pop_roundtrip() {
        let mut stack = UndoStack::new();
        stack.push(make_entry("first"));
        stack.push(make_entry("second"));
        assert_eq!(stack.count(), 2);

        let top = stack.pop().unwrap();
        assert_eq!(top.label.english(), "second");
        assert_eq!(stack.count(), 1);

        let next = stack.pop().unwrap();
        assert_eq!(next.label.english(), "first");
        assert!(stack.pop().is_none());
    }

    #[test]
    fn pop_on_empty_returns_none() {
        let mut stack = UndoStack::new();
        assert!(stack.pop().is_none());
    }

    // ── capacity cap ─────────────────────────────────────────────

    #[test]
    fn cap_at_max_history() {
        let mut stack = UndoStack::new();
        for i in 0..=(MAX_UNDO_HISTORY + 5) {
            stack.push(make_entry(&format!("op-{i}")));
        }
        // Never exceeds the cap
        assert_eq!(stack.count(), MAX_UNDO_HISTORY);
    }

    #[test]
    fn oldest_entry_evicted_when_over_cap() {
        let mut stack = UndoStack::new();
        // Fill exactly to cap
        for i in 0..MAX_UNDO_HISTORY {
            stack.push(make_entry(&format!("op-{i}")));
        }
        // Add one more — evicts op-0
        stack.push(make_entry("newest"));

        // Check that op-0 is gone
        let labels: Vec<_> = stack.entries.iter().map(|e| e.label.english()).collect();
        assert!(
            !labels.iter().any(|label| label == "op-0"),
            "op-0 should have been evicted"
        );
        assert!(labels.iter().any(|label| label == "newest"));
        assert_eq!(stack.count(), MAX_UNDO_HISTORY);
    }

    // ── expiry ───────────────────────────────────────────────────

    #[test]
    fn expired_entries_not_counted() {
        let mut stack = UndoStack::new();
        stack.push(make_entry("live"));
        stack
            .entries
            .push(UndoEntry::expired_entry("dead", no_files()));
        // 2 raw entries, 1 expired → count = 1
        assert_eq!(stack.entries.len(), 2);
        assert_eq!(stack.count(), 1);
    }

    #[test]
    fn pop_skips_and_removes_expired_entries() {
        let mut stack = UndoStack::new();
        stack
            .entries
            .push(UndoEntry::expired_entry("old-expired", no_files()));
        stack.push(make_entry("live"));

        let popped = stack.pop().unwrap();
        assert_eq!(popped.label.english(), "live");
        // expired one should have been purged by pop()
        assert_eq!(stack.entries.len(), 0);
    }

    #[test]
    fn purge_expired_removes_only_stale_entries() {
        let mut stack = UndoStack::new();
        stack.push(make_entry("live-a"));
        stack.push(make_entry("live-b"));
        stack
            .entries
            .push(UndoEntry::expired_entry("dead-1", no_files()));
        stack
            .entries
            .push(UndoEntry::expired_entry("dead-2", no_files()));

        let removed = stack.purge_expired();
        assert_eq!(removed, 2);
        assert_eq!(stack.count(), 2);
        let labels: Vec<_> = stack.entries.iter().map(|e| e.label.english()).collect();
        assert!(labels.iter().any(|label| label == "live-a"));
        assert!(labels.iter().any(|label| label == "live-b"));
    }

    // ── toast text ───────────────────────────────────────────────

    #[test]
    fn undo_toasts_render_the_label_with_the_sentence_around_it() {
        let label = msg!("workspace.undo.label.reset", commit = "a1b2c3d");
        assert_eq!(
            msg!("workspace.undo.done", label = &label).english(),
            "Undid: Reset to a1b2c3d"
        );
    }

    // ── undoing one entry in particular ──────────────────────────

    #[test]
    fn a_toast_takes_its_own_entry_and_only_once() {
        let mut stack = UndoStack::new();
        let first = stack.push(make_entry("first"));
        stack.push(make_entry("second"));

        assert_eq!(stack.take(first).unwrap().label.english(), "first");
        assert!(stack.take(first).is_none());
        assert_eq!(stack.latest().unwrap().label.english(), "second");
    }

    #[test]
    fn an_entry_that_could_not_be_undone_goes_back_where_it_was() {
        let mut stack = UndoStack::new();
        let first = stack.push(make_entry("first"));
        stack.push(make_entry("second"));

        let entry = stack.take(first).unwrap();
        stack.push(make_entry("third"));
        stack.put_back(entry);

        let labels: Vec<_> = stack.entries.iter().map(|e| e.label.english()).collect();
        assert_eq!(labels, ["first", "second", "third"]);
    }

    // ── worktree apply/revert undo ───────────────────────────────

    #[test]
    fn an_apply_undo_entry_carries_the_bytes_it_will_restore() {
        let mut stack = UndoStack::new();
        stack.push(UndoEntry::for_paths(
            Message::verbatim("Applied hunk 1 of src/main.rs from a1b2c3d"),
            UndoAction::RestoreWorktreeFiles {
                snapshots: vec![
                    rgitui_git::WorktreeFileSnapshot {
                        path: PathBuf::from("src/main.rs"),
                        before: Some(file_state(b"fn main() {}\n")),
                        expected_after: Some(file_state(b"fn main() { run(); }\n")),
                    },
                    rgitui_git::WorktreeFileSnapshot {
                        path: PathBuf::from("src/new.rs"),
                        before: None,
                        expected_after: Some(file_state(b"pub fn new() {}\n")),
                    },
                ],
            },
            PathBuf::from("/repo"),
            PathBuf::from("/repo"),
        ));

        let entry = stack.pop().expect("the entry should be undoable");
        let UndoAction::RestoreWorktreeFiles { snapshots } = entry.action else {
            panic!("expected a worktree restore, got {:?}", entry.action);
        };
        assert_eq!(snapshots.len(), 2);
        assert_eq!(snapshots[0].path, PathBuf::from("src/main.rs"));
        assert_eq!(
            snapshots[0]
                .before
                .as_ref()
                .map(|state| state.contents.as_slice()),
            Some(&b"fn main() {}\n"[..])
        );
        assert_eq!(
            snapshots[1].before, None,
            "a file the apply created must be recorded as absent so undo deletes it"
        );
        assert_eq!(
            entry.worktree_path,
            PathBuf::from("/repo"),
            "undo must route back to the worktree the files were written in"
        );
    }

    #[test]
    fn asynchronous_undo_entry_keeps_its_captured_origin_paths() {
        let entry = UndoEntry::for_paths(
            Message::verbatim("Applied a hunk"),
            UndoAction::RestoreWorktreeFiles { snapshots: vec![] },
            PathBuf::from("originating-repository"),
            PathBuf::from("originating-worktree"),
        );

        assert_eq!(entry.repo_path, PathBuf::from("originating-repository"));
        assert_eq!(entry.worktree_path, PathBuf::from("originating-worktree"));
    }
}

/// The undo stack's share of the heap census.
///
/// Every other node in the report is bounded by the repository or by a cache
/// with an entry count. This one is bounded by what the user did: an
/// [`UndoAction::RestoreWorktreeFiles`] entry carries the full before-and-after
/// bytes of every file an apply or revert touched, capped at
/// [`rgitui_git::MAX_UNDO_SNAPSHOT_BYTES`] per operation and
/// [`MAX_UNDO_HISTORY`] operations deep. Naming it separately is what makes
/// that product visible instead of leaving it as arithmetic nobody performs.
#[cfg(feature = "perf")]
mod census {
    use rgitui_perf::{Census, HeapSize};

    use super::{UndoAction, UndoEntry, UndoStack};

    impl HeapSize for UndoAction {
        fn heap_size(&self, census: &mut Census) -> usize {
            match self {
                // Object ids and a few short names.
                UndoAction::Reverse(_) => 0,
                UndoAction::RestoreWorktreeFiles { snapshots } => snapshots.heap_size(census),
            }
        }
    }

    impl HeapSize for UndoEntry {
        fn heap_size(&self, census: &mut Census) -> usize {
            // The label is a short `Message`, negligible beside the snapshots
            // and opaque to the census, so it is left out.
            self.action.heap_size(census)
                + self.repo_path.heap_size(census)
                + self.worktree_path.heap_size(census)
        }
    }

    impl HeapSize for UndoStack {
        fn heap_size(&self, census: &mut Census) -> usize {
            self.entries.heap_size(census)
        }

        fn heap_count(&self) -> Option<usize> {
            Some(self.entries.len())
        }
    }
}
