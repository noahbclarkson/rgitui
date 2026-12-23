use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Instant;

use futures::StreamExt;
use gpui::{AppContext, Context, Entity};
use rgitui_ai::{AiEvent, AiGenerator, GenerationId};
use rgitui_diff::{ConflictResolution, DiffOperation, DiffSource, DiffViewer, DiffViewerEvent};
use rgitui_git::{
    CommitCheckout, CommitInfo, GitOperationKind, GitOperationState, GitProject, GitProjectEvent,
    RebaseEntryAction, RebasePlanEntry, Signature,
};
use rgitui_graph::{GraphView, GraphViewEvent, WorktreeGraphInfo};
use rgitui_i18n::msg;
use rgitui_settings::DiffContentOptions;

use crate::commit_panel::StoppedOperation;

use crate::{
    cache::LruCache, BisectView, BisectViewEvent, BlameView, BlameViewEvent, BranchDialog,
    BranchDialogEvent, CommandPalette, CommandPaletteEvent, CommitPanel, CommitPanelEvent,
    ConfirmAction, ConfirmDialog, ConfirmDialogEvent, CreatePrDialog, CreatePrDialogEvent,
    DetailPanel, DetailPanelEvent, FileHistoryView, FileHistoryViewEvent, GlobalSearchView,
    GlobalSearchViewEvent, InteractiveRebase, InteractiveRebaseEvent, ReflogView, ReflogViewEvent,
    RenameDialog, RenameDialogEvent, RepoCloneDialog, RepoCloneEvent, RepoOpener, RepoOpenerEvent,
    ShortcutsHelp, ShortcutsHelpEvent, Sidebar, SidebarEvent, StashBranchDialog,
    StashBranchDialogEvent, StashSaveDialog, StashSaveDialogEvent, SubmoduleView,
    SubmoduleViewEvent, TagDialog, TagDialogEvent, ToastKind, Toolbar, ToolbarEvent,
    WorktreeDialog, WorktreeDialogEvent,
};

use super::{
    ActiveOperation, AiGenerationTarget, BottomPanelMode, OperationOutput, UndoAction,
    ViewCacheKey, ViewCaches, Workspace,
};

pub(super) fn build_worktree_graph_infos(
    worktrees: &[rgitui_git::WorktreeInfo],
) -> Vec<WorktreeGraphInfo> {
    worktrees
        .iter()
        .filter_map(|worktree| {
            let status = worktree.status.as_ref()?;
            let mut combined_breakdown = rgitui_graph::compute_breakdown(&status.staged);
            for (kind, count) in rgitui_graph::compute_breakdown(&status.unstaged) {
                *combined_breakdown.entry(kind).or_insert(0) += count;
            }
            Some(WorktreeGraphInfo {
                name: worktree.name.clone(),
                is_current: worktree.is_current,
                head_oid: worktree.head_oid,
                staged_count: status.staged.len(),
                unstaged_count: status.unstaged.len(),
                combined_breakdown,
                worktree_path: worktree.path.clone(),
                branch: worktree.branch.clone(),
                head_detached: worktree.head_detached,
            })
        })
        .collect()
}

/// The working-tree status the UI should be showing, plus the checkout it
/// belongs to.
///
/// While a worktree is being inspected this is that worktree's status. When it
/// has not been computed yet the result is *empty*, never the main checkout's
/// status: showing the main repository's changed files under a banner that says
/// you are in a worktree — with staging routed by path to the worktree — is
/// worse than showing nothing for the moment it takes the status to land.
/// Divergence counts for the branch the active checkout has out.
///
/// The toolbar's push/pull buttons and the status bar both label themselves
/// with that branch, so both have to count it. `branches().find(|b| b.is_head)`
/// is the *main* checkout's branch, which is a different branch entirely while
/// a linked worktree is being inspected.
pub(super) fn active_branch_ahead_behind(
    tab: &super::ProjectTab,
    proj: &GitProject,
) -> (usize, usize) {
    let active_branch = match &tab.inspecting_worktree {
        Some(inspecting) => proj.head_branch_at(&inspecting.path),
        None => proj.head_branch().map(str::to_string),
    };
    active_branch
        .and_then(|name| {
            proj.branches()
                .iter()
                .find(|branch| !branch.is_remote && branch.name == name)
        })
        .map(|branch| (branch.ahead_count(), branch.behind_count()))
        .unwrap_or((0, 0))
}

fn active_worktree_status(
    tab: &super::ProjectTab,
    proj: &GitProject,
) -> (
    std::sync::Arc<rgitui_git::WorkingTreeStatus>,
    std::path::PathBuf,
) {
    if let Some(inspecting) = &tab.inspecting_worktree {
        let status = proj
            .worktree_at(&inspecting.path)
            .and_then(|worktree| worktree.status.clone())
            .unwrap_or_default();
        (status, inspecting.path.clone())
    } else {
        (proj.status_arc(), proj.repo_path().to_path_buf())
    }
}

/// Extracts a clean commit subject from a git stash message.
///
/// git stash produces messages like:
///   "WIP on main: abc1234 my last commit"
///   "On feature: def5678 WIP"
///   "On main: ghi9012"           ← no subject
///   custom message from -m
///
/// We strip the "WIP on <branch>: <sha>" or "On <branch>: <sha>" prefix
/// and return the meaningful subject. Falls back to "Stash" if the message
/// is blank.
fn extract_stash_summary(msg: &str) -> String {
    let first_line = msg.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return String::from("Stash");
    }

    // Strip "WIP on <branch>: <sha> " or "On <branch>: <sha> " prefix.
    // The pattern: "WIP on <branch>: " or "On <branch>: " followed by a 7-char SHA.
    if let Some(colon_pos) = first_line.find(':') {
        let before_colon = &first_line[..colon_pos];
        let after_colon = first_line[colon_pos + 1..].trim_start();

        // Check if "before_colon" is a valid branch reference prefix.
        // Valid forms: "WIP on <branch>" or "On <branch>"
        let branch_part = if let Some(stripped) = before_colon.strip_prefix("WIP on ") {
            stripped
        } else if let Some(stripped) = before_colon.strip_prefix("On ") {
            stripped
        } else {
            before_colon // custom message, no prefix
        };

        // Parse "<sha> <subject>" or "<sha>" after the colon.
        // git stash uses 7-char short SHAs. The subject is everything after the space.
        // If there is no space, or the prefix before the space is not a valid SHA,
        // treat the entire remaining string as the subject.
        let remaining = after_colon.trim_start();
        let subject = if let Some(space_pos) = remaining.find(' ') {
            let prefix = &remaining[..space_pos];
            let after = remaining[space_pos..].trim_start();
            // Valid SHA: 7 hex chars. git stash short SHAs are 7 chars.
            if prefix.len() == 7 && prefix.chars().all(|c| c.is_ascii_hexdigit()) {
                if after.is_empty() {
                    None
                } else {
                    Some(after.to_string())
                }
            } else {
                // Not a standard SHA — treat whole remaining as subject.
                Some(remaining.to_string())
            }
        } else {
            // No space at all — no subject.
            None
        };

        return subject.unwrap_or_else(|| branch_part.to_string());
    }

    // No colon — custom message, use the first line as-is.
    first_line.to_string()
}

pub(super) fn update_commit_panel_for_active_worktree(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) {
    let Some(tab) = workspace.tabs.get(workspace.active_tab) else {
        return;
    };
    let (staged_count, stopped) = {
        let proj = tab.project.read(cx);
        let (status, worktree_path) = active_worktree_status(tab, proj);
        let state = proj.repo_state_at(&worktree_path);
        let head = proj
            .worktree_at(&worktree_path)
            .and_then(|worktree| worktree.head_oid);
        (
            status.staged.len(),
            state.continue_subcommand().map(|_| StoppedOperation {
                worktree_path,
                state,
                head,
            }),
        )
    };
    let wants_message = tab.commit_panel.update(cx, |commit_panel, cx| {
        commit_panel.set_staged_count(staged_count, cx);
        commit_panel.set_stopped_operation(stopped.clone(), cx)
    });
    let Some(stopped) = stopped.filter(|_| wants_message) else {
        return;
    };
    let commit_panel = tab.commit_panel.downgrade();
    cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
        let path = stopped.worktree_path.clone();
        let message = cx
            .background_executor()
            .spawn(async move { rgitui_git::prepared_commit_message(&path) })
            .await;
        if let Some(message) = message {
            commit_panel
                .update(cx, |panel, cx| {
                    panel.prefill_operation_message(&stopped, message, cx)
                })
                .ok();
        }
    })
    .detach();
}

pub(super) fn update_toolbar_for_active_worktree(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) {
    let Some(tab) = workspace.tabs.get(workspace.active_tab) else {
        return;
    };
    let (has_changes, has_stashes, ahead, behind, has_github_token) = {
        let proj = tab.project.read(cx);
        let (status, _) = active_worktree_status(tab, proj);
        let has_changes = !status.staged.is_empty() || !status.unstaged.is_empty();
        let has_stashes = !proj.stashes().is_empty();
        let (ahead, behind) = active_branch_ahead_behind(tab, proj);
        let has_github_token = tab.prs_panel.read(cx).github_token().is_some();
        (has_changes, has_stashes, ahead, behind, has_github_token)
    };
    let open_pr = workspace
        .active_branch_pull_request(cx)
        .map(|pull_request| pull_request.number);
    tab.toolbar.update(cx, |toolbar, cx| {
        toolbar.set_state(true, true, has_stashes, has_changes, has_github_token, cx);
        toolbar.set_ahead_behind(ahead, behind, cx);
        toolbar.set_open_pr(open_pr, cx);
    });
}

/// Enter (or leave, with `None`) worktree inspection on the active tab.
///
/// Every entry point routes through here so the four things that must move
/// together always do: the tab's inspection state, the watcher target on the
/// git project, the panels showing the previous checkout's content, and the
/// graph cursor sitting on a worktree pseudo-row.
pub(super) fn set_inspecting_worktree(
    workspace: &mut Workspace,
    inspecting: Option<super::InspectingWorktree>,
    cx: &mut Context<Workspace>,
) {
    set_inspecting_worktree_for_tab(workspace, workspace.active_tab, inspecting, cx);
}

/// As [`set_inspecting_worktree`], but for a specific tab. Watcher-driven
/// changes arrive for the tab that owns the emitting project, which is not
/// necessarily the tab the user is looking at.
pub(super) fn set_inspecting_worktree_for_tab(
    workspace: &mut Workspace,
    tab_index: usize,
    inspecting: Option<super::InspectingWorktree>,
    cx: &mut Context<Workspace>,
) {
    let Some(tab) = workspace.tabs.get_mut(tab_index) else {
        return;
    };
    let leaving = inspecting.is_none();
    let watch_path = inspecting.as_ref().map(|worktree| worktree.path.clone());
    tab.inspecting_worktree = inspecting;

    let project = tab.project.clone();
    let detail_panel = tab.detail_panel.clone();
    let diff_viewer = tab.diff_viewer.clone();
    let graph = tab.graph.clone();
    let shows_reflog = tab.bottom_panel_mode == BottomPanelMode::Reflog;

    project.update(cx, |proj, _| proj.set_inspected_worktree(watch_path));
    // HEAD's reflog is the checkout's own.
    if shows_reflog {
        workspace.load_reflog(project.clone(), cx);
    }
    if tab_index == workspace.active_tab {
        update_sidebar_for_active_worktree(workspace, cx);
    }
    detail_panel.update(cx, |dp, cx| dp.clear(cx));
    diff_viewer.update(cx, |dv, cx| dv.clear(cx));
    if leaving {
        graph.update(cx, |g, cx| g.clear_worktree_selection(cx));
    }
}

pub(super) fn update_sidebar_for_active_worktree(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) {
    let Some(tab) = workspace.tabs.get(workspace.active_tab) else {
        return;
    };
    let (status, selected_path) = {
        let proj = tab.project.read(cx);
        active_worktree_status(tab, proj)
    };
    tab.sidebar.update(cx, |sidebar, cx| {
        sidebar.update_status(status.staged.clone(), status.unstaged.clone(), cx);
        sidebar.set_selected_worktree_by_path(Some(&selected_path), cx);
    });
    update_commit_panel_for_active_worktree(workspace, cx);
    update_toolbar_for_active_worktree(workspace, cx);
}

pub(super) fn subscribe_interactive_rebase(
    cx: &mut Context<Workspace>,
    interactive_rebase: &Entity<InteractiveRebase>,
) {
    cx.subscribe(
        interactive_rebase,
        |this, _ir, event: &InteractiveRebaseEvent, cx| match event {
            InteractiveRebaseEvent::Execute(entries) => {
                use crate::interactive_rebase::RebaseAction;

                if let Some(tab) = this.tabs.get(this.active_tab) {
                    let plan: Vec<RebasePlanEntry> = entries
                        .iter()
                        .map(|e| RebasePlanEntry {
                            oid: e.oid.clone(),
                            message: e.original_message.clone(),
                            action: match &e.action {
                                RebaseAction::Pick => RebaseEntryAction::Pick,
                                RebaseAction::Reword(msg) => {
                                    let m = if msg.is_empty() {
                                        e.original_message.clone()
                                    } else {
                                        msg.clone()
                                    };
                                    RebaseEntryAction::Reword(m)
                                }
                                RebaseAction::Squash => RebaseEntryAction::Squash,
                                RebaseAction::Fixup => RebaseEntryAction::Fixup,
                                RebaseAction::Drop => RebaseEntryAction::Drop,
                            },
                        })
                        .collect();

                    let project = tab.project.clone();
                    // The rebase reports its own progress and outcome through
                    // `OperationUpdated`, so nothing is announced here.
                    project.update(cx, |proj, cx| {
                        proj.rebase_interactive(plan, cx).detach();
                    });
                }
            }
            InteractiveRebaseEvent::Cancel => {
                cx.notify();
            }
        },
    )
    .detach();
}

/// The commit panel a generation was started from.
///
/// Routing by `active_tab` meant that switching tabs mid-generation wrote the
/// message describing repo `foo`'s staged diff into repo `bar`'s commit box.
/// Looking the panel up by repo path fixed that but replaced it with a subtler
/// one: `effective_repo_path` moves when the user enters or leaves an inspected
/// worktree, so a generation that outlived that click matched no tab at all.
/// The panel handle is therefore captured at dispatch, in
/// [`register_ai_target`], and matched by sequence.
fn commit_panel_for(workspace: &Workspace, id: &GenerationId) -> Option<Entity<CommitPanel>> {
    workspace
        .operations
        .ai_target
        .as_ref()
        .filter(|target| target.sequence == id.sequence)
        .and_then(|target| target.panel.upgrade())
}

/// Forget the captured panel once a generation reaches a terminal event.
fn clear_ai_target(workspace: &mut Workspace, id: &GenerationId) {
    if workspace
        .operations
        .ai_target
        .as_ref()
        .is_some_and(|target| target.sequence == id.sequence)
    {
        workspace.operations.ai_target = None;
    }
}

pub(super) fn subscribe_ai(cx: &mut Context<Workspace>, ai: &Entity<AiGenerator>) {
    cx.subscribe(ai, |this, ai, event: &AiEvent, cx| match event {
        AiEvent::GenerationStarted(id) => {
            if let Some(panel) = commit_panel_for(this, id) {
                panel.update(cx, |cp, cx| cp.begin_ai_generation(cx));
            }
            // The status bar alone. A toast here was a third signal for one
            // event, and it expired at 3s while a tool-calling generation runs
            // 30s or more.
            this.set_status_message(msg!("workspace.ai.generating"), cx);
        }
        AiEvent::ToolCallStarted(id, description) => {
            // Routed to the chip as well as the status bar: this text is the
            // real progress trace ("Reading diff.rs"), and it used to go only
            // to the least-watched surface in the app.
            if let Some(panel) = commit_panel_for(this, id) {
                let description = description.clone();
                panel.update(cx, |cp, cx| cp.set_ai_progress(Some(description), cx));
            }
            this.set_status_message(
                msg!("workspace.ai.progress", step = description.clone()),
                cx,
            );
        }
        AiEvent::GenerationCompleted(id, result) => {
            let panel = commit_panel_for(this, id);
            clear_ai_target(this, id);
            let Some(panel) = panel else {
                // The tab closed mid-flight. Nothing to write to, and nothing
                // to report.
                return;
            };
            let usage = result.usage;
            match result.output.clone() {
                rgitui_ai::AiOutput::Message(message) => {
                    panel.update(cx, |cp, cx| cp.apply_ai_message(message, usage, cx));
                    this.set_status_message(msg!("workspace.ai.ready"), cx);
                }
                rgitui_ai::AiOutput::Alternatives(alternatives) => {
                    panel.update(cx, |cp, cx| {
                        cp.show_ai_alternatives(alternatives, usage, cx)
                    });
                    this.set_status_message(msg!("workspace.ai.alternatives_ready"), cx);
                }
                // Pull requests are drafted by their own dialog's generator,
                // so a commit panel never receives one.
                rgitui_ai::AiOutput::PullRequest { .. } => {
                    panel.update(cx, |cp, cx| cp.cancel_ai_generation(cx));
                }
            }
        }
        AiEvent::GenerationFailed(id, failure) => {
            log::error!("AI generation failed: {}", failure);
            if let Some(panel) = commit_panel_for(this, id) {
                panel.update(cx, |cp, cx| cp.fail_ai_generation(cx));
            }
            clear_ai_target(this, id);
            this.set_status_message(failure.message.clone(), cx);
            // Sticky, and carrying the fix: an AI failure is almost always a
            // key or a model choice, both of which live one click away.
            let workspace = cx.entity().downgrade();
            this.show_toast_with_action(
                failure.message.translated().to_string(),
                ToastKind::Error,
                rgitui_i18n::t!("workspace.ai.open_settings").to_string(),
                move |_event, _window, cx| {
                    workspace
                        .update(cx, |this, cx| this.open_ai_settings(cx))
                        .ok();
                },
                cx,
            );
        }
        AiEvent::GenerationCancelled(id) => {
            // Back to idle, not to failed: the user asked for this, and a red
            // "AI failed — retry" control is the wrong answer to it.
            if let Some(panel) = commit_panel_for(this, id) {
                panel.update(cx, |cp, cx| cp.cancel_ai_generation(cx));
            }
            clear_ai_target(this, id);
            this.set_status_message(msg!("workspace.ai.cancelled"), cx);
        }
        AiEvent::RateLimited { wait } => {
            // Info, not an error, and deliberately without touching any
            // panel's spinner: reporting the cooldown as a failure used to
            // clear the indicator of a request that was still running.
            let message = msg!("workspace.ai.cooldown", seconds = wait.as_secs() + 1);
            // A refused request that nothing else is covering leaves the user
            // watching a button they just pressed do nothing: retrying inside
            // the cooldown clears the "AI failed" marker first, so the status
            // line was the only sign anything had happened at all.
            if !ai.read(cx).is_generating() {
                this.show_toast(message.translated().to_string(), ToastKind::Info, cx);
            }
            this.set_status_message(message, cx);
        }
    })
    .detach();
}

pub(super) fn subscribe_command_palette(
    cx: &mut Context<Workspace>,
    command_palette: &Entity<CommandPalette>,
) {
    cx.subscribe(
        command_palette,
        |this, _cp, event: &CommandPaletteEvent, cx| match event {
            CommandPaletteEvent::CommandSelected(cmd_id) => {
                this.execute_command(*cmd_id, cx);
            }
            CommandPaletteEvent::Dismissed => {}
        },
    )
    .detach();
}

pub(super) fn subscribe_branch_dialog(
    cx: &mut Context<Workspace>,
    branch_dialog: &Entity<BranchDialog>,
) {
    cx.subscribe(
        branch_dialog,
        |this, _bd, event: &BranchDialogEvent, cx| match event {
            BranchDialogEvent::CreateBranch { name, base_ref } => {
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    let project = tab.project.clone();
                    let name = name.clone();
                    let worktree_path = this.effective_worktree_path(cx);
                    let base = if base_ref.is_empty() {
                        None
                    } else {
                        Some(base_ref.as_str())
                    };
                    // The operation reports its own outcome when it finishes;
                    // a toast here would announce success before it happened.
                    project.update(cx, |proj, cx| {
                        proj.create_branch_at(&name, base, &worktree_path, cx)
                            .detach();
                    });
                }
            }
            BranchDialogEvent::Dismissed => {}
        },
    )
    .detach();
}

pub(super) fn subscribe_tag_dialog(cx: &mut Context<Workspace>, tag_dialog: &Entity<TagDialog>) {
    cx.subscribe(
        tag_dialog,
        |this, _td, event: &TagDialogEvent, cx| match event {
            TagDialogEvent::CreateTag { name, target_oid } => {
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    let project = tab.project.clone();
                    let name = name.clone();
                    let oid = *target_oid;
                    project.update(cx, |proj, cx| {
                        proj.create_tag(&name, oid, cx).detach();
                    });
                }
            }
            TagDialogEvent::Dismissed => {}
        },
    )
    .detach();
}

pub(super) fn subscribe_stash_save_dialog(
    cx: &mut Context<Workspace>,
    stash_save_dialog: &Entity<StashSaveDialog>,
) {
    cx.subscribe(
        stash_save_dialog,
        |this, _d, event: &StashSaveDialogEvent, cx| match event {
            StashSaveDialogEvent::CreateStash {
                message,
                include_untracked,
            } => {
                let worktree_path = this.effective_worktree_path(cx);
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    // Reports its own outcome when it finishes.
                    tab.project.update(cx, |proj, cx| {
                        proj.stash_save_at(
                            message.as_deref(),
                            *include_untracked,
                            &worktree_path,
                            cx,
                        )
                        .detach();
                    });
                }
            }
            StashSaveDialogEvent::Dismissed => {}
        },
    )
    .detach();
}

pub(super) fn subscribe_stash_branch_dialog(
    cx: &mut Context<Workspace>,
    stash_branch_dialog: &Entity<StashBranchDialog>,
) {
    cx.subscribe(
        stash_branch_dialog,
        |this, _d, event: &StashBranchDialogEvent, cx| match event {
            StashBranchDialogEvent::CreateBranch { name, stash_index } => {
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    let project = tab.project.clone();
                    let name = name.clone();
                    let idx = *stash_index;
                    let worktree_path = this.effective_worktree_path(cx);
                    // Reports its own progress and outcome.
                    project.update(cx, |proj, cx| {
                        proj.stash_branch_at(&name, idx, &worktree_path, cx)
                            .detach();
                    });
                }
            }
            StashBranchDialogEvent::Dismissed => {}
        },
    )
    .detach();
}

pub(super) fn subscribe_create_pr_dialog(
    cx: &mut Context<Workspace>,
    create_pr_dialog: &Entity<CreatePrDialog>,
) {
    cx.subscribe(
        create_pr_dialog,
        |this, _d, event: &CreatePrDialogEvent, cx| match event {
            CreatePrDialogEvent::PrCreated { number, url } => {
                // Refresh the PR list to show the new PR, bypassing the 60s fetch
                // cache (a plain fetch_prs would be suppressed and the new PR would
                // not appear for up to a minute).
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    tab.prs_panel.update(cx, |panel, cx| {
                        panel.force_fetch_prs(cx);
                    });
                }
                this.show_toast(
                    rgitui_i18n::t!("workspace.pr.created", number = number),
                    ToastKind::Success,
                    cx,
                );
                log::info!("Created PR #{}: {}", number, url);
            }
            CreatePrDialogEvent::Dismissed => {}
        },
    )
    .detach();
}

pub(super) fn subscribe_worktree_dialog(
    cx: &mut Context<Workspace>,
    worktree_dialog: &Entity<WorktreeDialog>,
) {
    cx.subscribe(
        worktree_dialog,
        |this, _wd, event: &WorktreeDialogEvent, cx| match event {
            WorktreeDialogEvent::CreateWorktree { name, path, branch } => {
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    let project = tab.project.clone();
                    let name = name.clone();
                    let path = std::path::PathBuf::from(path.clone());
                    let branch = branch.clone();
                    // Reports its own progress and outcome.
                    project.update(cx, |proj, cx| {
                        proj.create_worktree(name, path, branch, cx).detach();
                    });
                }
            }
            WorktreeDialogEvent::Dismissed => {}
        },
    )
    .detach();
}

pub(super) fn subscribe_rename_dialog(
    cx: &mut Context<Workspace>,
    rename_dialog: &Entity<RenameDialog>,
) {
    cx.subscribe(
        rename_dialog,
        |this, _rd, event: &RenameDialogEvent, cx| match event {
            RenameDialogEvent::Rename { old_name, new_name } => {
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    let project = tab.project.clone();
                    let old = old_name.clone();
                    let new = new_name.clone();
                    // Reports its own outcome when it finishes.
                    project.update(cx, |proj, cx| {
                        proj.rename_branch(&old, &new, cx).detach();
                    });
                }
            }
            RenameDialogEvent::Dismissed => {}
        },
    )
    .detach();
}

pub(super) fn subscribe_confirm_dialog(
    cx: &mut Context<Workspace>,
    confirm_dialog: &Entity<ConfirmDialog>,
) {
    cx.subscribe(
        confirm_dialog,
        |this, _cd, event: &ConfirmDialogEvent, cx| match event {
            ConfirmDialogEvent::Confirmed(action) => {
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    let project = tab.project.clone();
                    match action {
                        ConfirmAction::DiscardFile(path)
                        | ConfirmAction::DeleteUntrackedFile(path) => {
                            let path_buf = std::path::PathBuf::from(path);
                            let worktree_path = this.effective_worktree_path(cx);
                            project.update(cx, |proj, cx| {
                                proj.discard_changes_at(&[path_buf], &worktree_path, cx)
                                    .detach();
                            });
                        }
                        ConfirmAction::ForcePush => {
                            let worktree_path = this.effective_worktree_path(cx);
                            project.update(cx, |proj, cx| {
                                proj.push_default_at(true, &worktree_path, cx).detach();
                            });
                        }
                        ConfirmAction::BranchDelete(name) => {
                            let tip_oid = project
                                .read(cx)
                                .branches()
                                .iter()
                                .find(|b| b.name == *name)
                                .and_then(|b| b.tip_oid)
                                .map(|oid| oid.to_string());
                            let name = name.clone();
                            project.update(cx, |proj, cx| {
                                proj.delete_branch(&name, cx).detach();
                            });
                            if let Some(oid_hex) = tip_oid {
                                this.push_undo(
                                    msg!("workspace.undo.label.delete_branch", branch = &name),
                                    UndoAction::RecreateBranch { name, oid_hex },
                                    cx,
                                );
                                this.show_toast(
                                    rgitui_i18n::t!("workspace.undo.hint.branch_deleted"),
                                    ToastKind::Info,
                                    cx,
                                );
                            }
                        }
                        ConfirmAction::StashDrop(index) => {
                            let index = *index;
                            project.update(cx, |proj, cx| {
                                proj.stash_drop(index, cx).detach();
                            });
                        }
                        ConfirmAction::DiscardAll => {
                            // Discard what the user is *looking at*. Reading the
                            // main checkout's status here meant confirming
                            // "discard all" while inspecting a worktree stashed
                            // the main repository's work instead.
                            let worktree_path = this.effective_worktree_path(cx);
                            let has_changes = this
                                .tabs
                                .get(this.active_tab)
                                .map(|tab| {
                                    let (status, _) =
                                        active_worktree_status(tab, tab.project.read(cx));
                                    !status.staged.is_empty() || !status.unstaged.is_empty()
                                })
                                .unwrap_or(false);
                            if has_changes {
                                project.update(cx, |proj, cx| {
                                    proj.stash_save_at(
                                        Some("rgitui-undo-discard"),
                                        false,
                                        &worktree_path,
                                        cx,
                                    )
                                    .detach();
                                });
                                this.push_undo(
                                    msg!("workspace.undo.label.discard_all"),
                                    UndoAction::PopStash(0),
                                    cx,
                                );
                                this.show_toast(
                                    rgitui_i18n::t!("workspace.undo.hint.changes_discarded"),
                                    ToastKind::Info,
                                    cx,
                                );
                            }
                        }
                        ConfirmAction::CleanUntracked => {
                            let worktree_path = this.effective_worktree_path(cx);
                            project.update(cx, |proj, cx| {
                                proj.clean_untracked_at(&worktree_path, cx).detach();
                            });
                        }
                        ConfirmAction::TagDelete(name) => {
                            let tag_oid = project
                                .read(cx)
                                .tags()
                                .iter()
                                .find(|t| t.name == *name)
                                .map(|t| t.oid.to_string());
                            let name = name.clone();
                            project.update(cx, |proj, cx| {
                                proj.delete_tag(&name, cx).detach();
                            });
                            if let Some(oid_hex) = tag_oid {
                                this.push_undo(
                                    msg!("workspace.undo.label.delete_tag", tag = &name),
                                    UndoAction::RecreateTag { name, oid_hex },
                                    cx,
                                );
                                this.show_toast(
                                    rgitui_i18n::t!("workspace.undo.hint.tag_deleted"),
                                    ToastKind::Info,
                                    cx,
                                );
                            }
                        }
                        ConfirmAction::ResetHard(target) => {
                            let target = target.clone();
                            let worktree_path = this.effective_worktree_path(cx);
                            // The graph's first row is the repository-wide log,
                            // which is a different branch's tip whenever the
                            // inspected worktree is on its own branch. Undo has
                            // to put back the HEAD the reset moved, so it is
                            // read from that worktree, as the commit path does.
                            let previous_head_oid = project
                                .read(cx)
                                .head_oid_at(&worktree_path)
                                .map(|oid| oid.to_string());
                            project.update(cx, |proj, cx| {
                                if let Ok(oid) = git2::Oid::from_str(&target) {
                                    proj.reset_to_commit_at(oid, &worktree_path, cx).detach();
                                } else {
                                    proj.reset_hard_at(&worktree_path, cx).detach();
                                }
                            });
                            if let Some(oid_hex) = previous_head_oid {
                                this.push_undo(
                                    msg!(
                                        "workspace.undo.label.reset",
                                        commit = &target[..7.min(target.len())]
                                    ),
                                    UndoAction::ResetTo(oid_hex),
                                    cx,
                                );
                                this.show_toast(
                                    rgitui_i18n::t!("workspace.undo.hint.reset"),
                                    ToastKind::Info,
                                    cx,
                                );
                            }
                        }
                        ConfirmAction::ResetSoft(target) => {
                            let target = target.clone();
                            let worktree_path = this.effective_worktree_path(cx);
                            project.update(cx, |proj, cx| {
                                if let Ok(oid) = git2::Oid::from_str(&target) {
                                    proj.reset_soft_at(oid, &worktree_path, cx).detach();
                                }
                            });
                        }
                        ConfirmAction::ResetMixed(target) => {
                            let target = target.clone();
                            let worktree_path = this.effective_worktree_path(cx);
                            project.update(cx, |proj, cx| {
                                if let Ok(oid) = git2::Oid::from_str(&target) {
                                    proj.reset_mixed_at(oid, &worktree_path, cx).detach();
                                }
                            });
                        }
                        ConfirmAction::RemoveRemote(name) => {
                            let name = name.clone();
                            project.update(cx, |proj, cx| {
                                proj.remove_remote(&name, cx).detach();
                            });
                        }
                        ConfirmAction::AbortOperation(_) => {
                            let worktree_path = this.effective_worktree_path(cx);
                            project.update(cx, |proj, cx| {
                                proj.abort_operation_at(&worktree_path, cx).detach();
                            });
                        }
                        ConfirmAction::WorktreeRemoveWithBranch { path, branch } => {
                            let path = std::path::PathBuf::from(path);
                            let removing_inspected = this
                                .tabs
                                .get(this.active_tab)
                                .and_then(|tab| tab.inspecting_worktree.as_ref())
                                .is_some_and(|inspecting| inspecting.path == path);
                            if removing_inspected {
                                set_inspecting_worktree(this, None, cx);
                            }
                            let branch = branch.clone();
                            project.update(cx, |proj, cx| {
                                proj.remove_worktree_and_branch(path, branch, cx).detach();
                            });
                        }
                        ConfirmAction::WorktreeRemove(path) => {
                            let path = std::path::PathBuf::from(path.clone());
                            let removing_inspected = this
                                .tabs
                                .get(this.active_tab)
                                .and_then(|tab| tab.inspecting_worktree.as_ref())
                                .is_some_and(|inspecting| inspecting.path == path);
                            if removing_inspected {
                                set_inspecting_worktree(this, None, cx);
                            }
                            project.update(cx, |proj, cx| {
                                proj.remove_worktree(path, cx).detach();
                            });
                            update_sidebar_for_active_worktree(this, cx);
                        }
                    }
                }
            }
            ConfirmDialogEvent::Cancelled => {}
        },
    )
    .detach();
}

pub(super) fn subscribe_repo_opener(cx: &mut Context<Workspace>, repo_opener: &Entity<RepoOpener>) {
    cx.subscribe(
        repo_opener,
        |this, _ro, event: &RepoOpenerEvent, cx| match event {
            RepoOpenerEvent::OpenRepo(path) => {
                if let Err(e) = this.open_repo(path.clone(), cx) {
                    // Already a whole translated sentence: `open_repo` words
                    // its error with `workspace.open.failed`.
                    this.show_toast(e.to_string(), ToastKind::Error, cx);
                } else {
                    this.refresh_active_tab(cx);
                }
            }
            RepoOpenerEvent::Dismissed => {}
            RepoOpenerEvent::ShowCloneDialog => {
                // Show the clone dialog when user clicks Clone button
                this.dialogs.repo_clone_dialog.update(cx, |d, cx| {
                    d.show_visible(None, cx);
                });
            }
        },
    )
    .detach();
}

pub(super) fn subscribe_shortcuts_help(
    cx: &mut Context<Workspace>,
    shortcuts_help: &Entity<ShortcutsHelp>,
) {
    cx.subscribe(
        shortcuts_help,
        |this, _sh, event: &ShortcutsHelpEvent, cx| match event {
            // Handled here rather than in the panel so a failure to create the
            // file surfaces as a toast like every other error.
            ShortcutsHelpEvent::OpenKeymapFile => this.open_keymap_file(cx),
            ShortcutsHelpEvent::Dismissed => {}
        },
    )
    .detach();
}

pub(super) fn subscribe_global_search(
    cx: &mut Context<Workspace>,
    global_search: &Entity<GlobalSearchView>,
) {
    // Clone once before subscribe so we can use the owned clone inside the async block.
    let gs_for_async = global_search.clone();
    cx.subscribe(
        global_search,
        move |this, gs, event: &GlobalSearchViewEvent, cx| match event {
            GlobalSearchViewEvent::SearchSubmit { query, generation } => {
                let Some(project) = this.active_project().cloned() else {
                    return;
                };
                gs.update(cx, |g, cx| g.set_loading(true, cx));
                let gs_clone = gs_for_async.clone();
                let repo_path = project.read(cx).repo_path().to_path_buf();
                let generation = *generation;
                let task = project.update(cx, |proj, cx| proj.git_grep_async(query.clone(), cx));
                cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
                    let result = task.await;
                    this.update(cx, |workspace, cx| {
                        let same_repo = workspace.active_project().is_some_and(|active| {
                            active.read(cx).repo_path() == repo_path.as_path()
                        });
                        if !same_repo {
                            return;
                        }
                        match result {
                            Ok(results) => {
                                gs_clone.update(cx, |g, cx| g.set_results(generation, results, cx))
                            }
                            Err(e) => gs_clone.update(cx, |g, cx| {
                                g.set_error(generation, format!("Search failed: {}", e), cx)
                            }),
                        }
                    })
                    .ok();
                })
                .detach();
            }
            GlobalSearchViewEvent::ResultSelected { path, line_number } => {
                // Dismiss search panel
                gs.update(cx, |g, cx| g.hide(cx));

                // Need an open tab to show the diff in
                if this.tabs.is_empty() {
                    return;
                }

                // Get repo_path before borrowing this mutably for the tab
                let repo_path = match this.active_project() {
                    Some(project) => project.read(cx).repo_path().to_path_buf(),
                    None => return,
                };

                let tab = &mut this.tabs[this.active_tab];
                tab.bottom_panel_mode = BottomPanelMode::Diff;
                cx.notify();

                let dv = tab.diff_viewer.clone();
                let dp = tab.detail_panel.clone();
                let path_buf = std::path::PathBuf::from(&path);
                let path_for_toast = path.clone();
                let line_for_toast = *line_number;
                let request_generation = dv.update(cx, |dv, cx| {
                    dv.set_diff_loading(path.clone(), DiffSource::Worktree, cx)
                });
                let options = diff_content_options(cx);

                cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                    let path_buf_owned = path_buf;
                    let path_str = path_buf_owned.to_string_lossy().to_string();
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            rgitui_git::compute_file_diff(
                                &repo_path,
                                &path_buf_owned,
                                false,
                                options,
                            )
                        })
                        .await;
                    cx.update(|cx| {
                        if dv.read(cx).generation() != request_generation {
                            return;
                        }
                        match result {
                            Ok(diff) => {
                                let path_str_owned = path_str.clone();
                                let line_owned = line_for_toast;
                                dv.update(cx, move |dv, cx| {
                                    dv.set_diff(diff, path_str_owned, DiffSource::Worktree, cx);
                                    // The match can be anywhere in the file,
                                    // not only where it differs from the index.
                                    dv.reveal_file_line(line_owned, cx);
                                });
                                dp.update(cx, |dp, cx| dp.clear(cx));
                            }
                            Err(e) => {
                                log::error!("Failed to get diff for search result: {}", e);
                                dv.update(cx, |dv, cx| {
                                    dv.set_error(
                                        format!("Failed to load '{}': {}", path_str, e),
                                        cx,
                                    )
                                });
                            }
                        }
                    });
                })
                .detach();

                this.show_toast(
                    format!("{}:{}", path_for_toast, line_for_toast),
                    ToastKind::Info,
                    cx,
                );
            }
            GlobalSearchViewEvent::Dismissed => {
                gs.update(cx, |g, cx| g.hide(cx));
                if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                    if tab.bottom_panel_mode == BottomPanelMode::GlobalSearch {
                        tab.bottom_panel_mode = BottomPanelMode::Diff;
                    }
                }
                cx.notify();
            }
        },
    )
    .detach();
}

// ---- Per-tab subscriptions (called from open_repo) ----

/// Entities a per-tab project subscription updates in response to
/// `GitProjectEvent`s. Grouping them keeps `subscribe_project` under the
/// argument-count lint without an allow attribute.
pub(super) struct ProjectSubscriptions<'a> {
    pub project: &'a Entity<GitProject>,
    pub graph: &'a Entity<GraphView>,
    pub sidebar: &'a Entity<Sidebar>,
    pub diff_viewer: &'a Entity<DiffViewer>,
    pub detail_panel: &'a Entity<DetailPanel>,
    pub toolbar: &'a Entity<Toolbar>,
    pub diff_cache: Arc<Mutex<CommitDiffCache>>,
    pub diff_prefetch: DiffPrefetchScheduler,
}

pub(super) fn subscribe_project(cx: &mut Context<Workspace>, subs: ProjectSubscriptions) {
    let project = subs.project;
    let graph = subs.graph.clone();
    let sidebar = subs.sidebar.clone();
    let toolbar = subs.toolbar.clone();
    let diff_viewer = subs.diff_viewer.clone();
    let detail_panel_ref = subs.detail_panel.clone();
    let diff_cache = subs.diff_cache;
    let diff_prefetch = subs.diff_prefetch;
    let has_prewarmed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // The commit list whose authors were last handed to the avatar resolver.
    // Most refreshes reuse the list, and then there is nobody new to look up.
    let mut authors_resolved_for: std::sync::Weak<Vec<rgitui_git::CommitInfo>> =
        std::sync::Weak::new();

    cx.subscribe(project, {
        move |this, project, event: &GitProjectEvent, cx| match event {
            GitProjectEvent::AheadBehindRefreshed => {
                // The overview shows each worktree's drift from the trunk,
                // which this pass counts.
                this.refresh_worktree_views(&project, cx);
                // `is_head` is the branch the *main* checkout has out. Reading
                // it here would undo the inspected worktree's own counts every
                // time this fires — which is after every refresh and every
                // staging operation, so the toolbar would spend most of its
                // life labelled with a branch the user is not on.
                update_toolbar_for_active_worktree(this, cx);
            }
            GitProjectEvent::WorktreePatchApplied {
                label,
                snapshots,
                repo_path,
                worktree_path,
            } => {
                // No git command reverses a working-tree rewrite, so the
                // pre-operation bytes are what goes on the undo stack.
                this.push_undo_for_paths(
                    label.clone(),
                    UndoAction::RestoreWorktreeFiles {
                        snapshots: snapshots.clone(),
                    },
                    repo_path.clone(),
                    worktree_path.clone(),
                    cx,
                );
            }
            GitProjectEvent::RepositoryChanged
            | GitProjectEvent::StatusChanged
            | GitProjectEvent::HeadChanged
            | GitProjectEvent::RefsChanged => {
                // Every tab keeps its worktree marks current, so a tab in the
                // background can show that a worktree moved on.
                this.refresh_worktree_views(&project, cx);
                // A tab in the background needs only its tab-bar mark redrawn,
                // and that reads the project directly. Everything else waits
                // until the tab is brought forward: `set_active_tab` replays
                // this event then.
                if !this
                    .tabs
                    .get(this.active_tab)
                    .is_some_and(|tab| tab.project == project)
                {
                    cx.notify();
                    return;
                }
                let (commits, has_more, branches, tags, remotes, stashes, worktrees, authors) = {
                    let proj = project.read(cx);
                    let commits = proj.recent_commits_arc();
                    let has_more = proj.has_more_commits();
                    let branches = proj.branches().to_vec();
                    let tags = proj.tags().to_vec();
                    let remotes = proj.remotes().to_vec();
                    let stashes = proj.stashes().to_vec();
                    // Cheap: each worktree's status is a shared `Arc`.
                    let worktrees = proj.worktrees().to_vec();
                    // Deduplicated by borrowed email, not an owned copy of one,
                    // and only for a commit list not already looked at.
                    let fresh_list =
                        !std::sync::Weak::ptr_eq(&authors_resolved_for, &Arc::downgrade(&commits));
                    let authors: Vec<String> = if fresh_list {
                        authors_resolved_for = Arc::downgrade(&commits);
                        let mut seen: std::collections::HashSet<&str> =
                            std::collections::HashSet::new();
                        commits
                            .iter()
                            .filter(|c| seen.insert(c.author.email.as_str()))
                            .map(|c| c.author.email.clone())
                            .collect()
                    } else {
                        Vec::new()
                    };
                    (
                        commits, has_more, branches, tags, remotes, stashes, worktrees, authors,
                    )
                };
                crate::avatar_resolver::resolve_avatars(authors, cx);

                let worktree_graph_infos = build_worktree_graph_infos(&worktrees);
                let worktrees_for_sidebar = worktrees.clone();
                let head_detached = project.read(cx).is_head_detached();
                graph.update(cx, |g, cx| {
                    g.set_commits(commits, cx);
                    g.set_head_detached(head_detached, cx);
                    g.set_all_loaded(!has_more, cx);
                    g.set_worktree_statuses(worktree_graph_infos, cx);
                });

                detail_panel_ref.update(cx, |dp, cx| dp.refresh_working_tree(&worktrees, cx));
                sidebar.update(cx, |s, cx| {
                    s.update_branches(branches, cx);
                    s.update_tags(tags, cx);
                    s.update_remotes(remotes, cx);
                    s.update_stashes(stashes, cx);
                    s.update_worktrees(worktrees_for_sidebar, cx);
                });

                // The palette filters against a cached context, and a refresh is
                // what moves the state it reads: stashes, changes, remotes and
                // the branch to switch back to. Without this a command stayed
                // hidden, or on offer, until some unrelated selection or tab
                // change happened to rebuild the context.
                if this
                    .tabs
                    .get(this.active_tab)
                    .is_some_and(|tab| tab.project == project)
                {
                    this.update_command_context(cx);
                }

                // Remotes load asynchronously after a tab opens (the initial
                // refresh emits StatusChanged), so reconfigure this project's
                // GitHub panels now that the remote may be known. Without this
                // the Issues/PRs panels stay stuck on "No GitHub remote
                // configured" until something triggers on_settings_changed.
                // configure() is idempotent, so repeated refreshes are cheap.
                let github_panels = this.tabs.iter().find(|t| t.project == project).map(|t| {
                    (
                        t.project.clone(),
                        t.issues_panel.clone(),
                        t.prs_panel.clone(),
                    )
                });
                if let Some((proj, issues_panel, prs_panel)) = github_panels {
                    this.configure_github_panels(&proj, &issues_panel, &prs_panel, cx);
                }

                // Leave worktree inspection only when the worktree itself is
                // gone (removed or pruned) — never merely because it became
                // clean. Committing everything is not a request to be teleported
                // back to the main checkout with the sidebar, commit panel and
                // toolbar all swapping underneath you.
                //
                // Scoped to the tab whose project fired this event — NOT the
                // active tab. A background tab's watcher event must not clear the
                // active tab's inspected worktree.
                let vanished_worktree = this
                    .tabs
                    .iter()
                    .position(|t| t.project == project)
                    .and_then(|tab_index| {
                        let inspecting = this.tabs[tab_index].inspecting_worktree.as_ref()?;
                        if worktrees.iter().any(|wt| wt.path == inspecting.path) {
                            return None;
                        }
                        Some((tab_index, inspecting.name.clone()))
                    });
                if let Some((tab_index, name)) = vanished_worktree {
                    set_inspecting_worktree_for_tab(this, tab_index, None, cx);
                    this.show_toast(
                        rgitui_i18n::t!("workspace.worktree.vanished", name = name),
                        ToastKind::Warning,
                        cx,
                    );
                }

                update_sidebar_for_active_worktree(this, cx);

                // Refresh diff viewer if currently displaying a working-tree
                // diff. Commit and stash diffs are immutable (don't refresh)
                // and three-way conflict diffs are owned by the merge flow.
                // Without this gate, the refresh would replace whatever was
                // shown with an unstaged working-tree diff of the same path —
                // emptying the panel when the path has no working-tree
                // changes (e.g. while viewing a commit diff).
                let conflict_view_path = {
                    let viewer = diff_viewer.read(cx);
                    viewer
                        .is_conflict_view_active()
                        .then(|| viewer.file_path().map(str::to_string))
                        .flatten()
                };
                if let Some(conflict_path) = conflict_view_path {
                    let worktree_path = this
                        .tabs
                        .iter()
                        .find(|tab| tab.project == project)
                        .map(|tab| tab.effective_repo_path(cx))
                        .unwrap_or_else(|| project.read(cx).repo_path().to_path_buf());
                    let still_conflicted = project
                        .read(cx)
                        .conflicted_files_at(&worktree_path)
                        .iter()
                        .any(|file| file.path == std::path::Path::new(&conflict_path));
                    if !still_conflicted {
                        diff_viewer.update(cx, |viewer, cx| viewer.clear(cx));
                    }
                }

                let refresh_state = {
                    let dv = diff_viewer.read(cx);
                    if dv.is_conflict_view_active() || dv.source().is_historical() {
                        None
                    } else {
                        let is_staged = dv.source().offers(DiffOperation::Unstage);
                        dv.file_path().map(|p| (p.to_string(), is_staged))
                    }
                };
                if let Some((path_str, is_staged)) = refresh_state {
                    // Capture the viewer generation at the moment we commit to
                    // this refresh. If the user selects a different file or commit
                    // while the diff computes, the generation changes and we skip
                    // applying — a stale recompute must not clobber the newer
                    // selection (nor its detail panel).
                    let viewer_generation = diff_viewer.read(cx).generation();
                    let dp = detail_panel_ref.clone();
                    // Recompute against the checkout the diff was read from. Using
                    // the main repository here found no changes for a file that is
                    // only modified inside an inspected worktree, and the empty
                    // result below cleared the pane on every refresh.
                    let repo_path = this
                        .tabs
                        .iter()
                        .find(|tab| tab.project == project)
                        .map(|tab| tab.effective_repo_path(cx))
                        .unwrap_or_else(|| project.read(cx).repo_path().to_path_buf());
                    let dv = diff_viewer.clone();
                    let path_str_for_spawn = path_str.clone();
                    let path_str_for_update = path_str.clone();
                    let options = diff_content_options(cx);
                    cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                        let result = cx
                            .background_executor()
                            .spawn(async move {
                                rgitui_git::compute_file_diff(
                                    &repo_path,
                                    std::path::Path::new(&path_str_for_spawn),
                                    is_staged,
                                    options,
                                )
                            })
                            .await;
                        if let Ok(diff) = result {
                            cx.update(|cx| {
                                // Bail if a newer selection superseded this refresh.
                                if dv.read(cx).generation() != viewer_generation {
                                    return;
                                }
                                if diff.hunks.is_empty() {
                                    // The displayed file no longer has working-tree
                                    // changes (e.g. it was discarded or fully
                                    // staged). Clear rather than render an empty
                                    // pane for a file that's left the change set.
                                    dv.update(cx, |dv, cx| dv.clear(cx));
                                    dp.update(cx, |dp, cx| dp.clear(cx));
                                } else {
                                    dv.update(cx, |dv, cx| {
                                        let source = DiffSource::working_tree(is_staged);
                                        if dv.matches_current_diff(
                                            &path_str_for_update,
                                            &source,
                                            &diff,
                                        ) {
                                            return;
                                        }
                                        dv.set_diff(diff, path_str_for_update, source, cx);
                                    });
                                    // The detail panel only ever shows commit/stash
                                    // details, never the working tree. Keep it
                                    // cleared while a working-tree diff is shown.
                                    dp.update(cx, |dp, cx| dp.clear(cx));
                                }
                            });
                        }
                    })
                    .detach();
                }

                // Pre-warm diff cache once for the first 30 commits.
                if has_prewarmed.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    // Already prewarmed — skip on subsequent StatusChanged events
                } else {
                    let proj = project.read(cx);
                    let options = diff_content_options(cx);
                    let prewarm_oids: Vec<git2::Oid> = {
                        let cached = diff_cache.lock().unwrap();
                        proj.recent_commits()
                            .iter()
                            .take(30)
                            .map(|c| c.oid)
                            .filter(|oid| !cached.contains(&CommitDiffKey { oid: *oid, options }))
                            .collect()
                    };
                    if !prewarm_oids.is_empty() {
                        let repo_path = proj.repo_path().to_path_buf();
                        log::debug!("diff_prewarm: starting for {} commits", prewarm_oids.len());
                        diff_prefetch.enqueue(repo_path, prewarm_oids, cx);
                    }
                } // end prewarm gate
            }
            GitProjectEvent::OperationUpdated(update) => {
                let is_running = update.state == GitOperationState::Running;
                let operation_id = update.id;
                // An automatic fetch stays quiet when it works and reports a
                // failure once, not on every interval.
                let announce = this.observe_network_operation(&project, update, cx);
                // Everything kept past this event holds the `Message` and
                // translates it when drawn; only the toasts, which are gone in
                // seconds, are translated here.
                let failure = match &update.details {
                    Some(details) => msg!(
                        "workspace.operation.failure",
                        summary = &update.summary,
                        details = details
                    ),
                    None => update.summary.clone(),
                };

                match update.state {
                    GitOperationState::Running => {
                        this.set_status_message(update.summary.clone(), cx);
                        this.operations.active_git_operation = Some(update.clone());
                        this.operations.active_operations.push(ActiveOperation {
                            id: operation_id,
                            label: update.summary.clone(),
                            started_at: Instant::now(),
                        });
                        // No toast: the status bar reports the operation while
                        // it runs, and the outcome gets one when it finishes.
                    }
                    GitOperationState::Succeeded => {
                        this.operations
                            .active_operations
                            .retain(|op| op.id != operation_id);
                        if matches!(
                            update.kind,
                            rgitui_git::GitOperationKind::Fetch
                                | rgitui_git::GitOperationKind::Pull
                        ) {
                            this.note_fetched(&project);
                        }
                        this.set_status_message(update.summary.clone(), cx);
                        if this
                            .operations
                            .active_git_operation
                            .as_ref()
                            .is_some_and(|op| op.id == operation_id)
                        {
                            this.operations.active_git_operation = None;
                        }
                        if this
                            .operations
                            .last_failed_git_operation
                            .as_ref()
                            .is_some_and(|op| update.kind.settles(op.kind))
                        {
                            this.operations.last_failed_git_operation = None;
                        }
                        if let Some(details) = update
                            .details
                            .as_ref()
                            .filter(|details| announce && !details.translated().is_empty())
                        {
                            let now = Instant::now();
                            this.operations.last_operation_output = Some(OperationOutput {
                                operation: update.kind.name(),
                                output: details.clone(),
                                is_error: false,
                                timestamp: now,
                                expanded: false,
                            });
                            this.schedule_operation_output_auto_hide(now, cx);
                        }
                        if announce {
                            this.show_toast(update.summary.translated(), ToastKind::Success, cx);
                        }
                    }
                    GitOperationState::Failed => {
                        this.operations
                            .active_operations
                            .retain(|op| op.id != operation_id);
                        if this
                            .operations
                            .active_git_operation
                            .as_ref()
                            .is_some_and(|op| op.id == operation_id)
                        {
                            this.operations.active_git_operation = None;
                        }
                        this.operations.last_failed_git_operation = Some(update.clone());
                        if announce {
                            this.set_status_message(failure.clone(), cx);
                            let error_output =
                                update.details.clone().unwrap_or_else(|| failure.clone());
                            this.operations.last_operation_output = Some(OperationOutput {
                                operation: update.kind.name(),
                                output: error_output,
                                is_error: true,
                                timestamp: Instant::now(),
                                expanded: true,
                            });
                            this.show_toast(failure.translated(), ToastKind::Error, cx);
                        }
                    }
                    // Stopped on request: said plainly, with no failure banner
                    // or retry, since nothing went wrong.
                    GitOperationState::Cancelled => {
                        this.operations
                            .active_operations
                            .retain(|op| op.id != operation_id);
                        if this
                            .operations
                            .active_git_operation
                            .as_ref()
                            .is_some_and(|op| op.id == operation_id)
                        {
                            this.operations.active_git_operation = None;
                        }
                        this.set_status_message(update.summary.clone(), cx);
                        if announce {
                            this.show_toast(update.summary.translated(), ToastKind::Info, cx);
                        }
                    }
                }

                toolbar.update(cx, |tb, cx| {
                    tb.set_fetching(is_running && update.kind == GitOperationKind::Fetch, cx);
                    tb.set_pulling(is_running && update.kind == GitOperationKind::Pull, cx);
                    tb.set_pushing(is_running && update.kind.is_push(), cx);
                });
            }
        }
    })
    .detach();
}

pub(super) fn subscribe_sidebar(
    cx: &mut Context<Workspace>,
    project: &Entity<GitProject>,
    sidebar: &Entity<Sidebar>,
    diff_viewer: &Entity<DiffViewer>,
    detail_panel: &Entity<DetailPanel>,
) {
    let project = project.clone();
    let diff_viewer = diff_viewer.clone();
    let detail_panel_ref = detail_panel.clone();
    let sidebar_owned = sidebar.clone();
    let sidebar_ref = sidebar_owned.clone();
    // Shadow the original parameter so the `move` closure doesn't capture it
    let sidebar = sidebar_owned;

    cx.subscribe(&sidebar, {
        move |this, _sidebar, event: &SidebarEvent, cx| match event {
            SidebarEvent::WorktreeReview(_)
            | SidebarEvent::WorktreeOpenTerminal(_)
            | SidebarEvent::WorktreeOpenEditor(_)
            | SidebarEvent::WorktreeCreatePr(_)
            | SidebarEvent::WorktreeRemoveWithBranch(_)
            | SidebarEvent::WorktreeSetLocked(..)
            | SidebarEvent::WorktreePrune
            | SidebarEvent::BranchReview(_) => this.handle_worktree_sidebar_event(event, cx),
            SidebarEvent::FileSelected { path, staged } => {
                log::info!("FileSelected: path={} staged={}", path, staged);
                let path_buf = std::path::PathBuf::from(path);
                let p = path.clone();
                let is_staged = *staged;
                let repo_path = this.effective_worktree_path(cx);
                let dv = diff_viewer.clone();
                let dp = detail_panel_ref.clone();
                let source = DiffSource::working_tree(is_staged);
                let request_generation = dv.update(cx, |dv, cx| {
                    dv.set_diff_loading(p.clone(), source.clone(), cx)
                });
                dp.update(cx, |panel, cx| panel.clear(cx));
                let options = diff_content_options(cx);

                cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            rgitui_git::compute_file_diff(&repo_path, &path_buf, is_staged, options)
                        })
                        .await;
                    cx.update(|cx| match result {
                        Ok(diff) => {
                            dv.update(cx, |dv, cx| {
                                if dv.generation() != request_generation
                                    || dv.file_path() != Some(p.as_str())
                                {
                                    return;
                                }
                                dv.set_diff(diff, p, source, cx)
                            });
                        }
                        Err(error) => {
                            log::error!("Failed to get diff: {}", error);
                            dv.update(cx, |dv, cx| {
                                if dv.generation() == request_generation
                                    && dv.file_path() == Some(p.as_str())
                                {
                                    dv.set_error(format!("Failed to load '{}': {}", p, error), cx);
                                }
                            });
                        }
                    });
                })
                .detach();
            }
            SidebarEvent::ConflictFileSelected(path) => {
                let path_buf = std::path::PathBuf::from(path);
                let path_string = path.clone();
                let repo_path = this
                    .tabs
                    .iter()
                    .find(|tab| tab.sidebar == sidebar_ref)
                    .map(|tab| tab.effective_repo_path(cx))
                    .unwrap_or_else(|| this.effective_worktree_path(cx));
                let dv = diff_viewer.clone();
                let dp = detail_panel_ref.clone();
                let request_generation = dv.update(cx, |dv, cx| {
                    dv.set_conflict_loading(path_string.clone(), cx)
                });
                dp.update(cx, |panel, cx| panel.clear(cx));
                cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            rgitui_git::compute_three_way_conflict_diff(&repo_path, &path_buf)
                        })
                        .await;
                    cx.update(|cx| {
                        dv.update(cx, |dv, cx| {
                            if dv.generation() != request_generation
                                || dv.file_path() != Some(path_string.as_str())
                            {
                                return;
                            }
                            match result {
                                Ok(three_way_diff) => dv.set_three_way_diff(three_way_diff, cx),
                                Err(error) => dv.set_error(
                                    format!("Failed to load '{}': {}", path_string, error),
                                    cx,
                                ),
                            }
                        });
                    });
                })
                .detach();
            }
            SidebarEvent::StageFile(path) => {
                let path_buf = std::path::PathBuf::from(path);
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.stage_files_at(&[path_buf], &worktree_path, cx)
                        .detach();
                });
            }
            SidebarEvent::UnstageFile(path) => {
                let path_buf = std::path::PathBuf::from(path);
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.unstage_files_at(&[path_buf], &worktree_path, cx)
                        .detach();
                });
            }
            SidebarEvent::StageAll => {
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.stage_all_at(&worktree_path, cx).detach();
                });
            }
            SidebarEvent::UnstageAll => {
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.unstage_all_at(&worktree_path, cx).detach();
                });
            }
            SidebarEvent::BranchCheckout(name) => {
                let name = name.clone();
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.checkout_branch_at(&name, &worktree_path, cx).detach();
                });
            }
            SidebarEvent::RemoteFetch(name) => {
                let name = name.clone();
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.fetch_at(&name, &worktree_path, cx).detach();
                });
            }
            SidebarEvent::RemotePull(name) => {
                let name = name.clone();
                let local_changes = Workspace::pull_local_changes_setting(cx);
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.pull_at(&name, local_changes, &worktree_path, cx)
                        .detach();
                });
            }
            SidebarEvent::RemotePush(name) => {
                let name = name.clone();
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.push_at(&name, false, &worktree_path, cx).detach();
                });
            }
            SidebarEvent::RemoteRemove(name) => {
                let name = name.clone();
                this.dialogs.confirm_dialog.update(cx, |cd, cx| {
                    cd.show_visible(ConfirmAction::RemoveRemote(name), cx);
                });
            }
            SidebarEvent::DiscardFile(path) => {
                let untracked = this.tabs.get(this.active_tab).is_some_and(|tab| {
                    let (status, _) = active_worktree_status(tab, tab.project.read(cx));
                    status.unstaged.iter().any(|file| {
                        file.kind == rgitui_git::FileChangeKind::Untracked
                            && file.path.display().to_string() == *path
                    })
                });
                let action = if untracked {
                    ConfirmAction::DeleteUntrackedFile(path.clone())
                } else {
                    ConfirmAction::DiscardFile(path.clone())
                };
                this.dialogs.confirm_dialog.update(cx, |cd, cx| {
                    cd.show_visible(action, cx);
                });
            }
            SidebarEvent::StashSelected(index) => {
                let idx = *index;
                let repo_path = project.read(cx).repo_path().to_path_buf();
                let dv = diff_viewer.clone();
                let dp = detail_panel_ref.clone();
                // Capture stash metadata before spawning so we can build a synthetic CommitInfo
                let stash_info = project
                    .read(cx)
                    .stashes()
                    .get(idx)
                    .map(|s| (s.message.clone(), s.oid));
                let request_generation = dv.update(cx, |dv, cx| dv.begin_diff_request(cx));
                let options = diff_content_options(cx);
                cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                    let result = cx
                        .background_executor()
                        .spawn(
                            async move { rgitui_git::compute_stash_diff(&repo_path, idx, options) },
                        )
                        .await;
                    cx.update(|cx| {
                        if dv.read(cx).generation() != request_generation {
                            return;
                        }
                        match result {
                            Ok(commit_diff) => {
                                // Show first file in diff viewer immediately. A stash is
                                // an immutable snapshot, so it must carry `Stash`
                                // provenance — otherwise the viewer treats it as an
                                // unstaged working-tree diff and the StatusChanged
                                // refresh above would clobber it. Without the stash's
                                // identity there is no honest provenance to attach, so
                                // show nothing rather than something mislabelled; the
                                // detail panel is cleared below for the same reason.
                                match (commit_diff.files.first(), stash_info.as_ref()) {
                                    (Some(first_file), Some((_, oid))) => {
                                        let path = first_file.path.display().to_string();
                                        let source = DiffSource::Stash(oid.to_string());
                                        dv.update(cx, |dv, cx| {
                                            dv.set_diff(first_file.clone(), path, source, cx)
                                        });
                                    }
                                    (Some(_), None) => {
                                        log::warn!(
                                            "stash {} is missing from the cached stash list; \
                                         skipping its diff",
                                            idx
                                        );
                                        dv.update(cx, |dv, cx| dv.clear(cx));
                                    }
                                    (None, _) => {
                                        dv.update(cx, |dv, cx| dv.clear(cx));
                                    }
                                }
                                // Populate detail panel with the full stash file list so users
                                // can click any file in the stash to view its diff.
                                if let Some((msg, oid)) = stash_info {
                                    let unknown_sig = Signature {
                                        name: String::from("stash"),
                                        email: String::new(),
                                    };
                                    // git stash messages are "WIP on <branch>: <sha> <subject>" or
                                    // "On <branch>: <sha> <subject>". We want just the subject.
                                    // Strip the WIP/On prefix and the trailing hash+subject.
                                    let summary = extract_stash_summary(&msg);
                                    let synthetic = CommitInfo {
                                        oid,
                                        short_id: oid.to_string()[..7].to_string(),
                                        summary,
                                        message: msg,
                                        author: unknown_sig.clone(),
                                        committer: unknown_sig,
                                        co_authors: vec![],
                                        time: chrono::Utc::now(),
                                        parent_oids: vec![],
                                        refs: vec![],
                                        is_signed: false,
                                    };
                                    dp.update(cx, |dp, cx| {
                                        dp.set_stash(synthetic, commit_diff, cx)
                                    });
                                } else {
                                    dp.update(cx, |dp, cx| dp.clear(cx));
                                }
                            }
                            Err(e) => {
                                log::error!("Failed to get stash diff: {}", e);
                                dv.update(cx, |dv, cx| {
                                    dv.set_error(format!("Failed to load stash: {}", e), cx)
                                });
                            }
                        }
                    });
                })
                .detach();
            }
            SidebarEvent::TagSelected(name) => {
                let proj = project.read(cx);
                if let Ok(oid) = proj.resolve_tag_to_oid(name) {
                    if let Some(tab) = this.tabs.get(this.active_tab) {
                        tab.graph.update(cx, |g, cx| {
                            g.scroll_to_commit(oid, cx);
                        });
                    }
                } else {
                    log::warn!("Could not resolve tag '{}' to a commit", name);
                }
            }
            SidebarEvent::WorktreeSelected(index) => {
                let path = project
                    .read(cx)
                    .worktrees()
                    .get(*index)
                    .map(|worktree| worktree.path.clone());
                if let Some(path) = path {
                    this.inspect_worktree_at(&path, cx);
                }
            }
            SidebarEvent::WorktreeCreate => {
                let branch = project.read(cx).head_branch().map(|s| s.to_string());
                this.dialogs.worktree_dialog.update(cx, |wd, cx| {
                    wd.show_visible(branch, cx);
                });
            }
            SidebarEvent::WorktreeRemove(index) => {
                let worktrees = project.read(cx).worktrees().to_vec();
                if let Some(wt) = worktrees.get(*index) {
                    if wt.is_current {
                        this.show_toast(
                            rgitui_i18n::t!("workspace.worktree.remove_current"),
                            ToastKind::Error,
                            cx,
                        );
                    } else {
                        let path = wt.path.to_string_lossy().to_string();
                        this.dialogs.confirm_dialog.update(cx, |cd, cx| {
                            cd.show_visible(ConfirmAction::WorktreeRemove(path), cx);
                        });
                    }
                }
            }
            SidebarEvent::BranchSelected(name) => {
                let proj = project.read(cx);
                if let Ok(oid) = proj.resolve_branch_to_oid(name) {
                    if let Some(tab) = this.tabs.get(this.active_tab) {
                        tab.graph.update(cx, |g, cx| {
                            g.scroll_to_commit(oid, cx);
                        });
                    }
                } else {
                    log::warn!("Could not resolve branch '{}' to a commit", name);
                }
            }
            SidebarEvent::BranchCopyName(name) => {
                let name = name.clone();
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(name.clone()));
                this.show_toast(
                    rgitui_i18n::t!("sidebar.branch_copied", name = name),
                    ToastKind::Info,
                    cx,
                );
            }
            SidebarEvent::MergeBranch(name) => {
                let name = name.clone();
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.merge_branch_at(&name, &worktree_path, cx).detach();
                });
            }
            SidebarEvent::BranchCreate => {
                let taken = this.local_branch_names(cx);
                this.dialogs.branch_dialog.update(cx, |bd, cx| {
                    bd.show_visible(None, taken, cx);
                });
            }
            SidebarEvent::BranchDelete(name) => this.confirm_branch_delete(name.clone(), cx),
            SidebarEvent::SectionsChanged(ids) => {
                this.layout.sidebar_sections = Some(ids.clone());
                this.schedule_layout_save(cx);
            }
            SidebarEvent::TagCheckout(name) => {
                let name = name.clone();
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.checkout_tag_at(&name, &worktree_path, cx).detach();
                });
            }
            SidebarEvent::TagDelete(name) => {
                let name = name.clone();
                this.dialogs.confirm_dialog.update(cx, |cd, cx| {
                    cd.show_visible(ConfirmAction::TagDelete(name), cx);
                });
            }
            SidebarEvent::StashApply(index) => {
                let index = *index;
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.stash_apply_at(index, &worktree_path, cx).detach();
                });
            }
            SidebarEvent::BranchRename(name) => {
                let name = name.clone();
                let taken = this.local_branch_names(cx);
                this.dialogs.rename_dialog.update(cx, |rd, cx| {
                    rd.show_visible(name, taken, cx);
                });
            }
            SidebarEvent::StashDrop(index) => {
                let index = *index;
                this.dialogs.confirm_dialog.update(cx, |cd, cx| {
                    cd.show_visible(ConfirmAction::StashDrop(index), cx);
                });
            }
            SidebarEvent::StashPop(index) => {
                let index = *index;
                let worktree_path = this.effective_worktree_path(cx);
                project.update(cx, |proj, cx| {
                    proj.stash_pop_at(index, &worktree_path, cx).detach();
                });
            }
            SidebarEvent::StashBranch(index) => {
                let index = *index;
                let taken = this.local_branch_names(cx);
                this.dialogs.stash_branch_dialog.update(cx, |d, cx| {
                    d.show_visible(index, taken, cx);
                });
            }
            SidebarEvent::ToggleDir(dir_key) => {
                let (prefix, dir) = dir_key.split_once(':').unwrap_or(("", ""));
                _sidebar.update(cx, |s, cx| {
                    s.toggle_dir(prefix, dir, cx);
                });
            }
            SidebarEvent::SetChangeLineStats(enabled) => {
                this.set_change_line_stats(*enabled, cx);
            }
        }
    })
    .detach();
}

/// A commit's diff as cached: the commit, and the options its diff was
/// computed under, so a diff of other options is never shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct CommitDiffKey {
    pub oid: git2::Oid,
    pub options: DiffContentOptions,
}

pub(super) type CommitDiffCache = LruCache<CommitDiffKey, Arc<rgitui_git::CommitDiff>>;

/// The options diffs are computed under now.
pub(super) fn diff_content_options(cx: &gpui::App) -> DiffContentOptions {
    cx.global::<rgitui_settings::SettingsState>()
        .settings()
        .diff
        .content_options()
}

/// How many speculative diffs may compute at once.
///
/// Deliberately leaves cores free. This is speculative work competing with the
/// diff the user is actually looking at, which is spawned on the same
/// executor; at four wide on a four-core machine the interactive diff waited
/// behind four stale prefetches, each measured at 25.6ms p95.
fn diff_prefetch_concurrency() -> usize {
    std::thread::available_parallelism()
        .map(|cores| cores.get().saturating_sub(2).max(1))
        .unwrap_or(1)
}

const DIFF_PREFETCH_BATCH_SIZE: usize = 32;

/// How many commits either side of a selected one have their diffs fetched
/// ahead.
///
/// It only has to stay ahead of the cursor. Held down, an arrow key repeats
/// about 30 times a second, and a speculative diff takes up to ~25 ms at p95
/// on one of the few cores the prefetch may use, so a round of prefetching
/// finishes before the cursor has moved more than a few rows; eight either
/// side is twice that. A page jump lands beyond any radius worth fetching, and
/// each diff fetched here stays in the tab's commit-diff cache, so a wider
/// radius would mostly fill memory with commits no one opens.
const PREFETCH_WINDOW: usize = 8;

/// Hard ceiling on queued speculative diffs.
///
/// Every selection offers its 16 nearest neighbours, so holding a key down
/// offers tens of thousands. Deduplication alone does not bound that — it only
/// stops the same commit being queued twice — and an unbounded queue drained
/// oldest-first spends its time on neighbourhoods the cursor left long ago.
const DIFF_PREFETCH_MAX_PENDING: usize = 64;

#[derive(Default)]
struct DiffPrefetchState {
    pending: VecDeque<(PathBuf, CommitDiffKey)>,
    scheduled: HashSet<CommitDiffKey>,
    running: bool,
}

/// Per-project bounded, singleflight scheduler for speculative commit diffs.
/// Interactive selections bypass this queue, while prewarm/neighbor work is
/// deduplicated and limited to a small number of background computations.
#[derive(Clone)]
pub(super) struct DiffPrefetchScheduler {
    cache: Arc<Mutex<CommitDiffCache>>,
    state: Arc<Mutex<DiffPrefetchState>>,
}

impl DiffPrefetchScheduler {
    pub(super) fn new(cache: Arc<Mutex<CommitDiffCache>>) -> Self {
        Self {
            cache,
            state: Arc::new(Mutex::new(DiffPrefetchState::default())),
        }
    }

    /// Fetch the diffs of `oids` ahead, under the options diffs are computed
    /// under now.
    fn enqueue(&self, repo_path: PathBuf, oids: Vec<git2::Oid>, cx: &mut Context<Workspace>) {
        let options = diff_content_options(cx);
        let keys = oids
            .into_iter()
            .map(|oid| CommitDiffKey { oid, options })
            .collect();
        let should_start = self.reserve(repo_path, keys);
        if !should_start {
            return;
        }

        let scheduler = self.clone();
        let background = cx.background_executor().clone();
        cx.spawn(async move |_, _| loop {
            let batch: Vec<_> = {
                let mut state = scheduler.state.lock().unwrap();
                // Newest first. The queue is a record of where the cursor has
                // been, and the entries most likely to be wanted are the ones
                // added last — draining oldest-first walks the user's history
                // in order while they wait for where they are now.
                let start = state.pending.len().saturating_sub(DIFF_PREFETCH_BATCH_SIZE);
                let batch: Vec<_> = state.pending.drain(start..).collect();
                if batch.is_empty() {
                    state.running = false;
                    return;
                }
                batch
            };

            let results: Vec<_> = futures::stream::iter(batch)
                .map(|(repo_path, key): (PathBuf, CommitDiffKey)| {
                    let background = background.clone();
                    async move {
                        let CommitDiffKey { oid, options } = key;
                        let result = background
                            .spawn(async move {
                                rgitui_git::compute_commit_diff(&repo_path, oid, options)
                            })
                            .await;
                        (key, result)
                    }
                })
                .buffer_unordered(diff_prefetch_concurrency())
                .collect()
                .await;

            let mut ok_count = 0;
            let mut completed = Vec::with_capacity(results.len());
            {
                let mut cache = scheduler.cache.lock().unwrap();
                for (key, result) in results {
                    completed.push(key);
                    if let Ok(commit_diff) = result {
                        ok_count += 1;
                        cache.insert(key, Arc::new(commit_diff));
                    }
                }
            }
            {
                let mut state = scheduler.state.lock().unwrap();
                for key in completed {
                    state.scheduled.remove(&key);
                }
            }
            log::debug!("diff_prefetch: cached {ok_count} speculative diffs");
        })
        .detach();
    }

    fn reserve(&self, repo_path: PathBuf, keys: Vec<CommitDiffKey>) -> bool {
        let uncached: Vec<_> = {
            let cached = self.cache.lock().unwrap();
            keys.into_iter()
                .filter(|key| !cached.contains(key))
                .collect()
        };
        if uncached.is_empty() {
            return false;
        }

        {
            let mut state = self.state.lock().unwrap();
            for key in uncached {
                if state.scheduled.insert(key) {
                    state.pending.push_back((repo_path.clone(), key));
                }
            }
            // Drop the oldest entries past the cap. They are the furthest from
            // where the cursor is now, and keeping them would only delay the
            // work that is still worth doing.
            while state.pending.len() > DIFF_PREFETCH_MAX_PENDING {
                if let Some((_, dropped)) = state.pending.pop_front() {
                    state.scheduled.remove(&dropped);
                }
            }
            if state.running || state.pending.is_empty() {
                false
            } else {
                state.running = true;
                true
            }
        }
    }
}

pub(super) fn subscribe_graph(
    cx: &mut Context<Workspace>,
    project: &Entity<GitProject>,
    graph: &Entity<GraphView>,
    diff_viewer: &Entity<DiffViewer>,
    detail_panel: &Entity<DetailPanel>,
    diff_cache: Arc<Mutex<CommitDiffCache>>,
    diff_prefetch: DiffPrefetchScheduler,
) {
    let project = project.clone();
    let diff_viewer = diff_viewer.clone();
    let detail_panel_ref = detail_panel.clone();

    let graph_entity = graph.clone();

    cx.subscribe(graph, {
        move |this, _graph, event: &GraphViewEvent, cx| {
            match event {
                // Availability of the multi-commit operations follows the graph
                // selection, so the palette context is refreshed here rather than
                // only after a repository refresh.
                GraphViewEvent::SelectionChanged => {
                    this.update_command_context(cx);
                }
                GraphViewEvent::CommitSelected(oid) => {
                    let commit_oid = *oid;
                    log::info!("CommitSelected: oid={:.7}", commit_oid);

                    // Extract everything we need from the project before
                    // releasing the immutable borrow on cx.
                    let (commit_info, repo_path, prefetch_oids) = {
                        let proj = project.read(cx);
                        let commits = proj.recent_commits();
                        let info = commits.iter().find(|c| c.oid == commit_oid).cloned();
                        let path = proj.repo_path().to_path_buf();

                        let mut oids = Vec::new();
                        if let Some(idx) = commits.iter().position(|c| c.oid == commit_oid) {
                            for delta in 1..=PREFETCH_WINDOW {
                                if let Some(prev_idx) = idx.checked_sub(delta) {
                                    if let Some(c) = commits.get(prev_idx) {
                                        oids.push(c.oid);
                                    }
                                }
                                if let Some(next_idx) = idx.checked_add(delta) {
                                    if let Some(c) = commits.get(next_idx) {
                                        oids.push(c.oid);
                                    }
                                }
                            }
                        }
                        (info, path, oids)
                    };

                    // Check cache synchronously — instant display on cache hit.
                    let options = diff_content_options(cx);
                    let cached = diff_cache.lock().unwrap().get(&CommitDiffKey {
                        oid: commit_oid,
                        options,
                    });
                    log::debug!(
                        "CommitSelected: diff_cache {}",
                        if cached.is_some() { "hit" } else { "miss" }
                    );
                    if let Some(cached) = cached {
                        let dv = diff_viewer.clone();
                        let dp = detail_panel_ref.clone();
                        let cached = cached.clone();
                        let display_generation = if let Some(first_file) = cached.files.first() {
                            let path = first_file.path.display().to_string();
                            let oid_str = commit_oid.to_string();
                            dv.update(cx, |dv, cx| {
                                dv.set_diff(
                                    first_file.clone(),
                                    path,
                                    DiffSource::Commit(oid_str),
                                    cx,
                                )
                            });
                            dv.read(cx).generation()
                        } else {
                            dv.update(cx, |dv, cx| dv.clear(cx));
                            dv.read(cx).generation()
                        };
                        // Everything but the signature and co-authors is known
                        // now, so the panel shows the commit straight away and
                        // those two arrive when the commit has been read.
                        match commit_info.clone() {
                            Some(info) => {
                                dp.update(cx, |dp, cx| dp.set_commit_arc(info, cached, cx));
                                let enrich_path = repo_path.clone();
                                cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                                    let enriched = cx
                                        .background_executor()
                                        .spawn(async move {
                                            rgitui_git::enrich_commit_info(&enrich_path, commit_oid)
                                        })
                                        .await;
                                    let Ok((is_signed, co_authors)) = enriched else {
                                        return;
                                    };
                                    cx.update(|cx| {
                                        if dv.read(cx).generation() != display_generation {
                                            return;
                                        }
                                        dp.update(cx, |dp, cx| {
                                            dp.update_commit_details(
                                                commit_oid, is_signed, co_authors, cx,
                                            )
                                        });
                                    });
                                })
                                .detach();
                            }
                            None => dp.update(cx, |dp, cx| dp.clear(cx)),
                        }
                    } else {
                        // Cache miss — submit selected commit first so it gets
                        // a thread pool slot before the prefetch tasks.
                        let dv = diff_viewer.clone();
                        let dp = detail_panel_ref.clone();
                        let cache = diff_cache.clone();
                        let oid_str = commit_oid.to_string();
                        let enrich_path = repo_path.clone();
                        let request_generation = dv.update(cx, |dv, cx| dv.begin_diff_request(cx));
                        // The author, date and message come from the loaded
                        // history, so they show now; the changed files fill in
                        // when the diff is ready. Leaving the previous commit up
                        // until then showed one commit's details under another
                        // commit's selection.
                        dp.update(cx, |dp, cx| match commit_info.clone() {
                            Some(info) => dp.show_commit_loading(info, cx),
                            None => dp.clear(cx),
                        });

                        cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                            // Compute diff and enrich commit info in parallel
                            let diff_task = cx.background_executor().spawn(async move {
                                rgitui_git::compute_commit_diff(&repo_path, commit_oid, options)
                            });
                            let enrich_task = cx.background_executor().spawn(async move {
                                rgitui_git::enrich_commit_info(&enrich_path, commit_oid)
                            });

                            let diff_result = diff_task.await;
                            let enrich_result = enrich_task.await;

                            cx.update(|cx| match diff_result {
                                Ok(commit_diff) => {
                                    let diff_arc = Arc::new(commit_diff);
                                    cache.lock().unwrap().insert(
                                        CommitDiffKey {
                                            oid: commit_oid,
                                            options,
                                        },
                                        diff_arc.clone(),
                                    );

                                    if dv.read(cx).generation() != request_generation {
                                        return;
                                    }

                                    if let Some(mut info) = commit_info {
                                        if let Ok((is_signed, co_authors)) = enrich_result {
                                            info.is_signed = is_signed;
                                            info.co_authors = co_authors;
                                        }
                                        dp.update(cx, |dp, cx| {
                                            dp.set_commit_arc(info, diff_arc.clone(), cx)
                                        });
                                    }
                                    if let Some(first_file) = diff_arc.files.first() {
                                        let path = first_file.path.display().to_string();
                                        dv.update(cx, |dv, cx| {
                                            dv.set_diff(
                                                first_file.clone(),
                                                path,
                                                DiffSource::Commit(oid_str),
                                                cx,
                                            )
                                        });
                                    } else {
                                        dv.update(cx, |dv, cx| dv.clear(cx));
                                    }
                                }
                                Err(e) => {
                                    log::error!("Failed to get commit diff: {}", e);
                                    if dv.read(cx).generation() == request_generation {
                                        dv.update(cx, |dv, cx| {
                                            dv.set_error(
                                                format!("Failed to load commit: {}", e),
                                                cx,
                                            )
                                        });
                                        dp.update(cx, |dp, cx| {
                                            dp.show_commit_failed(commit_oid, e.to_string(), cx)
                                        });
                                    }
                                }
                            });
                        })
                        .detach();
                    }

                    // Prefetch neighbors — runs in both cache hit and miss cases.
                    // On miss, this fires AFTER the selected commit task is queued,
                    // so the selected commit gets a thread pool slot first.
                    if !prefetch_oids.is_empty() {
                        log::debug!(
                            "diff_prefetch: starting for {} OIDs around {:.7}",
                            prefetch_oids.len(),
                            commit_oid
                        );
                        let prefetch_repo_path = project.read(cx).repo_path().to_path_buf();
                        diff_prefetch.enqueue(prefetch_repo_path, prefetch_oids, cx);
                    }
                }
                GraphViewEvent::CherryPick(oid) => {
                    let oid = *oid;
                    let worktree_path = this.effective_worktree_path(cx);
                    // The HEAD the undo will reset to, read from the checkout
                    // the cherry-pick is about to change. The repository-wide log's
                    // HEAD row is the main checkout's branch, which is a
                    // different commit whenever a worktree is being inspected.
                    let previous_head_oid: Option<String> = project
                        .read(cx)
                        .head_oid_at(&worktree_path)
                        .map(|oid| oid.to_string());

                    project.update(cx, |proj, cx| {
                        proj.cherry_pick_at(oid, &worktree_path, cx).detach();
                    });

                    if let Some(oid_hex) = previous_head_oid {
                        let label = msg!(
                            "workspace.undo.label.cherry_pick",
                            commit = &oid_hex[..7.min(oid_hex.len())]
                        );
                        this.push_undo(label, UndoAction::ResetTo(oid_hex), cx);
                    }
                }
                GraphViewEvent::RevertCommit(oid) => {
                    let oid = *oid;
                    let worktree_path = this.effective_worktree_path(cx);
                    // The HEAD the undo will reset to, read from the checkout
                    // the revert is about to change. The repository-wide log's
                    // HEAD row is the main checkout's branch, which is a
                    // different commit whenever a worktree is being inspected.
                    let previous_head_oid: Option<String> = project
                        .read(cx)
                        .head_oid_at(&worktree_path)
                        .map(|oid| oid.to_string());

                    project.update(cx, |proj, cx| {
                        proj.revert_commit_at(oid, &worktree_path, cx).detach();
                    });

                    if let Some(oid_hex) = previous_head_oid {
                        let label = msg!(
                            "workspace.undo.label.revert",
                            commit = &oid_hex[..7.min(oid_hex.len())]
                        );
                        this.push_undo(label, UndoAction::ResetTo(oid_hex), cx);
                    }
                }
                GraphViewEvent::CreateBranchAtCommit(oid) => {
                    let sha = oid.to_string();
                    let taken = this.local_branch_names(cx);
                    this.dialogs.branch_dialog.update(cx, |bd, cx| {
                        bd.show_visible(Some(sha), taken, cx);
                    });
                }
                GraphViewEvent::CheckoutCommit(oid) => {
                    let oid = *oid;
                    let worktree_path = this.effective_worktree_path(cx);
                    project.update(cx, |proj, cx| {
                        proj.checkout_commit_at(oid, &worktree_path, cx).detach();
                    });
                }
                GraphViewEvent::CommitActivated(oid) => {
                    let oid = *oid;
                    let worktree_path = this.effective_worktree_path(cx);
                    let checkout = {
                        let proj = project.read(cx);
                        let refs = proj
                            .recent_commits()
                            .iter()
                            .find(|commit| commit.oid == oid)
                            .map(|commit| commit.refs.as_slice())
                            .unwrap_or_default();
                        rgitui_git::commit_checkout(
                            refs,
                            proj.head_branch_at(&worktree_path).as_deref(),
                        )
                    };
                    match checkout {
                        CommitCheckout::AlreadyCheckedOut(branch) => {
                            this.show_toast(
                                rgitui_i18n::t!("workspace.checkout.already", branch = branch),
                                ToastKind::Info,
                                cx,
                            );
                        }
                        CommitCheckout::Branch(branch) => {
                            project.update(cx, |proj, cx| {
                                proj.checkout_branch_at(&branch, &worktree_path, cx)
                                    .detach();
                            });
                        }
                        CommitCheckout::Detached => {
                            project.update(cx, |proj, cx| {
                                proj.checkout_commit_at(oid, &worktree_path, cx).detach();
                            });
                        }
                    }
                }
                GraphViewEvent::CopyCommitSha(sha) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(sha.clone()));
                    let short = &sha[..7.min(sha.len())];
                    this.show_toast(
                        rgitui_i18n::t!("graph.copied.sha", sha = short.to_string()),
                        ToastKind::Success,
                        cx,
                    );
                }
                GraphViewEvent::CopyCommitMessage(msg) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(msg.clone()));
                    // Show first line of message as confirmation
                    let first_line = msg.lines().next().unwrap_or(msg);
                    let preview = if first_line.chars().count() > 40 {
                        format!("{}…", first_line.chars().take(40).collect::<String>())
                    } else {
                        first_line.to_string()
                    };
                    this.show_toast(
                        rgitui_i18n::t!("graph.copied.message", message = preview),
                        ToastKind::Success,
                        cx,
                    );
                }
                GraphViewEvent::CopyAuthorName(name) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(name.clone()));
                    this.show_toast(
                        rgitui_i18n::t!("graph.copied.author", author = name.clone()),
                        ToastKind::Success,
                        cx,
                    );
                }
                GraphViewEvent::CopyDate(date) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(date.clone()));
                    this.show_toast(
                        rgitui_i18n::t!("graph.copied.date", date = date.clone()),
                        ToastKind::Success,
                        cx,
                    );
                }
                GraphViewEvent::ViewOnGithub(oid) => {
                    let oid = *oid;
                    let remotes = project.read(cx).remotes();
                    let remote_url = remotes
                        .iter()
                        .find(|r| r.name == "origin")
                        .or_else(|| remotes.first())
                        .and_then(|r| r.url.clone());

                    if let Some(url) = remote_url {
                        if let Some((owner, repo)) =
                            crate::issues_panel::parse_github_owner_repo(&url)
                        {
                            let github_url =
                                format!("https://github.com/{}/{}/commit/{}", owner, repo, oid);
                            cx.open_url(&github_url);
                            this.show_toast(
                                rgitui_i18n::t!(
                                    "workspace.github.opening_commit",
                                    commit = &oid.to_string()[..7]
                                ),
                                ToastKind::Info,
                                cx,
                            );
                        } else {
                            this.show_toast(
                                rgitui_i18n::t!("workspace.github.unknown_host"),
                                ToastKind::Warning,
                                cx,
                            );
                        }
                    } else {
                        this.show_toast(
                            rgitui_i18n::t!("workspace.github.no_remote"),
                            ToastKind::Warning,
                            cx,
                        );
                    }
                }
                GraphViewEvent::CreateTagAtCommit(oid) => this.open_tag_dialog(*oid, cx),
                GraphViewEvent::ResetToCommit(oid) => {
                    let oid = *oid;
                    this.dialogs.confirm_dialog.update(cx, |cd, cx| {
                        cd.show_visible(ConfirmAction::ResetHard(oid.to_string()), cx);
                    });
                }
                GraphViewEvent::BisectGood(oid) => {
                    let oid = *oid;
                    let state = project.read(cx).repo_state();
                    if !matches!(state, rgitui_git::RepoState::Bisect) {
                        this.show_toast(
                            rgitui_i18n::t!("workspace.bisect.none"),
                            ToastKind::Warning,
                            cx,
                        );
                    } else {
                        project.update(cx, |proj, cx| {
                            proj.bisect_good(Some(oid), cx).detach();
                        });
                    }
                }
                GraphViewEvent::BisectBad(oid) => {
                    let oid = *oid;
                    let state = project.read(cx).repo_state();
                    if !matches!(state, rgitui_git::RepoState::Bisect) {
                        this.show_toast(
                            rgitui_i18n::t!("workspace.bisect.none"),
                            ToastKind::Warning,
                            cx,
                        );
                    } else {
                        project.update(cx, |proj, cx| {
                            proj.bisect_bad(Some(oid), cx).detach();
                        });
                    }
                }
                // Loading is shown on the graph's load-more row, where the
                // user clicked, and the "my commits" filter in the graph's
                // header; neither needs a toast.
                GraphViewEvent::LoadMoreCommits => {
                    let load = project.update(cx, |proj, cx| proj.load_more_commits(cx));
                    track_commit_page_load(&project, &graph_entity, load, cx);
                }
                GraphViewEvent::ToggleMyCommits => {
                    let is_active = graph_entity.update(cx, |g, _| g.my_commits_active());
                    let user_email = project.read(cx).current_user_email().map(String::from);
                    let load = project.update(cx, |proj, cx| {
                        if is_active {
                            proj.set_commit_author_filter(user_email);
                        } else {
                            proj.set_commit_author_filter(None);
                        }
                        proj.load_more_commits(cx)
                    });
                    track_commit_page_load(&project, &graph_entity, load, cx);
                }
                GraphViewEvent::WorktreeNodeSelected {
                    worktree_path,
                    name,
                } => {
                    let worktree_path = worktree_path.clone();
                    let name = name.clone();
                    let is_current = project
                        .read(cx)
                        .worktree_at(&worktree_path)
                        .is_some_and(|worktree| worktree.is_current);
                    let inspecting = (!is_current).then_some(super::InspectingWorktree {
                        name,
                        path: worktree_path.clone(),
                    });
                    set_inspecting_worktree(this, inspecting, cx);
                    this.mark_worktree_seen(&worktree_path, cx);
                    // Selecting the row cleared the details; say what the row
                    // is instead of "no commit selected".
                    let worktrees = project.read(cx).worktrees().to_vec();
                    detail_panel_ref.update(cx, |dp, cx| {
                        dp.show_working_tree(&worktree_path, &worktrees, cx)
                    });
                }
                GraphViewEvent::InteractiveRebase(target_oid) => {
                    this.open_interactive_rebase(Some(*target_oid), cx);
                }
                // The context-menu route to squashing. It lands on the same
                // helper as the `graph::SquashSelected` keystroke, so the
                // validation and the rejection wording cannot drift apart.
                GraphViewEvent::SquashSelected => this.squash_selected_commits(cx),
            }
        }
    })
    .detach();
}

/// Shows a page of history loading on the graph until `load` settles, and
/// reports a failure.
///
/// A request made while a page is already on its way settles at once, and so
/// does one a change of filter superseded, so the row follows what the
/// project is doing rather than the task that happened to finish.
fn track_commit_page_load(
    project: &Entity<GitProject>,
    graph: &Entity<GraphView>,
    load: gpui::Task<anyhow::Result<()>>,
    cx: &mut Context<Workspace>,
) {
    graph.update(cx, |g, cx| g.set_loading_more(true, cx));
    let project = project.downgrade();
    let graph = graph.downgrade();
    cx.spawn(async move |workspace, cx: &mut gpui::AsyncApp| {
        let result = load.await;
        let still_loading = project
            .read_with(cx, |project, _| project.is_loading_more_commits())
            .unwrap_or(false);
        graph
            .update(cx, |g, cx| g.set_loading_more(still_loading, cx))
            .ok();
        if let Err(error) = result {
            workspace
                .update(cx, |this, cx| {
                    this.show_toast(
                        rgitui_i18n::t!("graph.load_more_failed", error = error.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                })
                .ok();
        }
    })
    .detach();
}

pub(super) fn subscribe_detail_panel(
    cx: &mut Context<Workspace>,
    project: &Entity<GitProject>,
    diff_viewer: &Entity<DiffViewer>,
    detail_panel: &Entity<DetailPanel>,
) {
    let project = project.clone();
    let diff_viewer = diff_viewer.clone();
    let detail_panel_cloned = detail_panel.clone();

    cx.subscribe(detail_panel, {
        move |this, _dp, event: &DetailPanelEvent, cx| match event {
            DetailPanelEvent::FileSelected(file_diff, path, source) => {
                let p = path.clone();
                let fd = file_diff.clone();
                let source = source.clone();
                diff_viewer.update(cx, |dv, cx| {
                    dv.set_diff(fd, p, source, cx);
                });
            }
            DetailPanelEvent::CherryPick(sha) => {
                if let Some(project) = this.active_project().cloned() {
                    if let Ok(oid) = git2::Oid::from_str(sha) {
                        // Capture HEAD before cherry-pick for undo support
                        let worktree_path = this.effective_worktree_path(cx);
                        let previous_head_oid: Option<String> = project
                            .read(cx)
                            .head_oid_at(&worktree_path)
                            .map(|oid| oid.to_string());

                        project.update(cx, |proj, cx| {
                            proj.cherry_pick_at(oid, &worktree_path, cx).detach();
                        });

                        if let Some(oid_hex) = previous_head_oid {
                            let label = msg!(
                                "workspace.undo.label.cherry_pick",
                                commit = &oid_hex[..7.min(oid_hex.len())]
                            );
                            this.push_undo(label, UndoAction::ResetTo(oid_hex), cx);
                        }
                    }
                }
            }
            // Loading the commit again is selecting it again: the graph's
            // selection path is the one place that knows how.
            // One split for every tab, as the panel sizes are: the others
            // follow the one dragged, and the layout keeps it.
            DetailPanelEvent::MetadataHeightChanged(height) => {
                this.layout.detail_metadata_height = *height;
                this.sync_detail_split(cx);
                this.schedule_layout_save(cx);
            }
            DetailPanelEvent::RetryLoad(oid) => {
                let oid = *oid;
                let graph = this
                    .tabs
                    .iter()
                    .find(|tab| tab.detail_panel == detail_panel_cloned)
                    .map(|tab| tab.graph.clone());
                if let Some(graph) = graph {
                    graph.update(cx, |_, cx| cx.emit(GraphViewEvent::CommitSelected(oid)));
                }
            }
            DetailPanelEvent::NavigatePrevCommit | DetailPanelEvent::NavigateNextCommit => {
                let is_prev = matches!(event, DetailPanelEvent::NavigatePrevCommit);
                let proj = project.read(cx);
                let commits = proj.recent_commits();
                if commits.is_empty() {
                    return;
                }
                // Get current commit OID from detail panel's displayed commit
                let Some(current_oid) = detail_panel_cloned.read(cx).commit().map(|c| c.oid) else {
                    return;
                };
                let Some(pos) = commits.iter().position(|c| c.oid == current_oid) else {
                    return;
                };
                let target_pos = if is_prev {
                    pos.saturating_sub(1) // older = higher index (next older)
                } else {
                    pos.saturating_add(1) // newer = lower index (next newer)
                };
                if target_pos >= commits.len() || target_pos == pos {
                    return;
                }
                let target_oid = commits[target_pos].oid;
                let _ = proj;

                // Re-fetch commit info and diff for the target
                let repo_path = project.read(cx).repo_path().to_path_buf();
                let dv = diff_viewer.clone();
                let dp = detail_panel_cloned.clone();
                let project_for_async = project.clone();
                let request_generation = dv.update(cx, |dv, cx| dv.begin_diff_request(cx));
                let options = diff_content_options(cx);
                cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            rgitui_git::compute_commit_diff(&repo_path, target_oid, options)
                        })
                        .await;
                    cx.update(|cx| {
                        if dv.read(cx).generation() != request_generation {
                            return;
                        }
                        let commit_info = project_for_async
                            .read(cx)
                            .recent_commits()
                            .iter()
                            .find(|c| c.oid == target_oid)
                            .cloned();
                        match (commit_info, result) {
                            (Some(info), Ok(commit_diff)) => {
                                dp.update(cx, |dp, cx| {
                                    dp.set_commit(info.clone(), commit_diff.clone(), cx)
                                });
                                if let Some(first_file) = commit_diff.files.first() {
                                    let path = first_file.path.display().to_string();
                                    let oid_str = target_oid.to_string();
                                    dv.update(cx, |dv, cx| {
                                        dv.set_diff(
                                            first_file.clone(),
                                            path,
                                            DiffSource::Commit(oid_str),
                                            cx,
                                        )
                                    });
                                } else {
                                    dv.update(cx, |dv, cx| dv.clear(cx));
                                }
                            }
                            (_, Err(error)) => {
                                log::error!("Failed to get commit diff: {}", error);
                                dv.update(cx, |dv, cx| {
                                    dv.set_error(format!("Failed to load commit: {}", error), cx)
                                });
                            }
                            (None, Ok(_)) => {
                                dv.update(cx, |dv, cx| dv.clear(cx));
                            }
                        }
                    });
                })
                .detach();
            }
        }
    })
    .detach();
}

/// A diff viewer's request to read the diff it shows again under the options
/// in the settings.
struct ReloadRequest {
    path: String,
    source: DiffSource,
    /// The viewer's generation when it asked; the answer is shown only while
    /// it still is.
    generation: u64,
}

/// Read the diff `viewer` shows again under the options in the settings, and
/// show it while the viewer has not moved on. A commit's or stash's file list
/// in the detail panel is swapped for the one read under the new options, so
/// the next file picked there is under them too.
fn reload_diff(
    this: &Workspace,
    viewer: &Entity<DiffViewer>,
    caches: &ViewCaches,
    request: ReloadRequest,
    cx: &mut Context<Workspace>,
) {
    let Some(tab) = this.tabs.iter().find(|tab| tab.diff_viewer == *viewer) else {
        return;
    };
    let repo_path = tab.effective_repo_path(cx);
    let detail_panel = tab.detail_panel.clone();
    let options = diff_content_options(cx);
    let viewer = viewer.downgrade();
    let ReloadRequest {
        path,
        source,
        generation,
    } = request;
    let wanted = path.clone();
    let kind = source.clone();
    let show = move |result: anyhow::Result<Arc<rgitui_git::FileDiff>>, cx: &mut gpui::App| {
        viewer
            .update(cx, |dv, cx| {
                if dv.generation() != generation {
                    return;
                }
                match result {
                    Ok(diff) => dv.set_diff(diff, path.clone(), source.clone(), cx),
                    Err(error) => dv.set_error(format!("Failed to load '{path}': {error}"), cx),
                }
            })
            .ok();
    };
    match kind {
        DiffSource::Worktree | DiffSource::Index => {
            let staged = kind == DiffSource::Index;
            let file = std::path::PathBuf::from(&wanted);
            cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        rgitui_git::compute_file_diff(&repo_path, &file, staged, options)
                    })
                    .await;
                cx.update(|cx| show(result.map(Arc::new), cx));
            })
            .detach();
        }
        DiffSource::Commit(ref oid) | DiffSource::Stash(ref oid) => {
            let Ok(oid) = git2::Oid::from_str(oid) else {
                return show(Err(anyhow::anyhow!("'{oid}' is not a commit id")), cx);
            };
            let stash_index = match kind {
                DiffSource::Stash(_) => {
                    let index = tab
                        .project
                        .read(cx)
                        .stashes()
                        .iter()
                        .position(|stash| stash.oid == oid);
                    let Some(index) = index else {
                        return show(
                            Err(anyhow::anyhow!("This stash entry no longer exists.")),
                            cx,
                        );
                    };
                    Some(index)
                }
                _ => None,
            };
            let cache = caches.diff.clone();
            let cached = match stash_index {
                None => cache.lock().unwrap().get(&CommitDiffKey { oid, options }),
                Some(_) => None,
            };
            cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                let result = match cached {
                    Some(cached) => Ok(cached),
                    None => cx
                        .background_executor()
                        .spawn(async move {
                            match stash_index {
                                Some(index) => {
                                    rgitui_git::compute_stash_diff(&repo_path, index, options)
                                }
                                None => rgitui_git::compute_commit_diff(&repo_path, oid, options),
                            }
                        })
                        .await
                        .map(Arc::new),
                };
                cx.update(|cx| {
                    let commit_diff = match result {
                        Ok(commit_diff) => commit_diff,
                        Err(error) => return show(Err(error), cx),
                    };
                    if stash_index.is_none() {
                        cache
                            .lock()
                            .unwrap()
                            .insert(CommitDiffKey { oid, options }, Arc::clone(&commit_diff));
                    }
                    detail_panel.update(cx, |panel, cx| {
                        panel.replace_diff(oid, Arc::clone(&commit_diff), cx)
                    });
                    let file = commit_diff
                        .files
                        .iter()
                        .find(|file| file.path.to_string_lossy() == wanted.as_str())
                        .cloned();
                    match file {
                        Some(file) => show(Ok(file), cx),
                        None => show(
                            Err(anyhow::anyhow!("This file is not part of the change.")),
                            cx,
                        ),
                    }
                });
            })
            .detach();
        }
        // A review is read again from what its source names: the two
        // commits it compared, or the commit it started at and the checkout
        // whose working tree it ran on to.
        DiffSource::Compare { ref from, ref to } => {
            let (from, to) = (from.clone(), to.clone());
            reload_review(cx, detail_panel, kind.clone(), wanted, show, move || {
                rgitui_git::compute_compare_diff(&repo_path, &from, &to, options)
            });
        }
        DiffSource::Checkout {
            ref base,
            ref checkout,
        } => {
            let (base, checkout) = (base.clone(), checkout.clone());
            reload_review(cx, detail_panel, kind.clone(), wanted, show, move || {
                rgitui_git::compute_checkout_diff(&checkout, &base, options)
            });
        }
    }
}

/// Read the review `source` names again with `read`, off the UI thread. Its
/// file list in the detail panel is swapped for the one just read, so the
/// next file picked there is under the same options, and `show` is handed
/// the file `wanted`.
fn reload_review(
    cx: &mut Context<Workspace>,
    detail_panel: Entity<DetailPanel>,
    source: DiffSource,
    wanted: String,
    show: impl FnOnce(anyhow::Result<Arc<rgitui_git::FileDiff>>, &mut gpui::App) + 'static,
    read: impl FnOnce() -> anyhow::Result<rgitui_git::CommitDiff> + Send + 'static,
) {
    cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
        let result = cx.background_executor().spawn(async move { read() }).await;
        cx.update(|cx| {
            let diff = match result {
                Ok(diff) => Arc::new(diff),
                Err(error) => return show(Err(error), cx),
            };
            let file = diff
                .files
                .iter()
                .find(|file| file.path.to_string_lossy() == wanted.as_str())
                .cloned();
            detail_panel.update(cx, |panel, cx| panel.replace_review_diff(&source, diff, cx));
            match file {
                Some(file) => show(Ok(file), cx),
                None => show(
                    Err(anyhow::anyhow!("This file is not part of the change.")),
                    cx,
                ),
            }
        });
    })
    .detach();
}

pub(super) fn subscribe_diff_viewer(
    cx: &mut Context<Workspace>,
    project: &Entity<GitProject>,
    diff_viewer: &Entity<DiffViewer>,
    caches: ViewCaches,
) {
    let project = project.clone();
    let diff_viewer_ref = diff_viewer.clone();
    // The prefetch waiting for this diff to settle. Replacing it drops the
    // previous one, which cancels it before it has started any git process.
    let mut pending_prefetch: Option<gpui::Task<()>> = None;

    cx.subscribe(diff_viewer, {
        move |this, _dv, event: &DiffViewerEvent, cx| {
            if let DiffViewerEvent::NothingToActOn(reason) = event {
                let message = match reason {
                    rgitui_diff::NothingToActOn::NoCursor => {
                        rgitui_i18n::t!("diff.nothing.no_cursor")
                    }
                    rgitui_diff::NothingToActOn::NoChangedLines => {
                        rgitui_i18n::t!("diff.nothing.no_changed_lines")
                    }
                    rgitui_diff::NothingToActOn::NotInDiff => {
                        rgitui_i18n::t!("diff.nothing.not_in_diff")
                    }
                    rgitui_diff::NothingToActOn::NotRenderable => {
                        rgitui_i18n::t!("diff.nothing.not_renderable")
                    }
                    rgitui_diff::NothingToActOn::WhitespaceIgnored => {
                        rgitui_i18n::t!("diff.nothing.whitespace_ignored")
                    }
                };
                this.show_toast(message.to_string(), ToastKind::Info, cx);
                return;
            }
            if let DiffViewerEvent::ReloadRequested {
                path,
                source,
                generation,
            } = event
            {
                let request = ReloadRequest {
                    path: path.clone(),
                    source: source.clone(),
                    generation: *generation,
                };
                reload_diff(this, &diff_viewer_ref, &caches, request, cx);
                return;
            }
            if let DiffViewerEvent::ContentRequested(request) = event {
                // Read from the checkout the content names, or else the
                // worktree of the tab that owns this viewer: "the file on
                // disk" and "the staged blob" differ between linked worktrees
                // of one repository.
                let repo_path = request.checkout.clone().unwrap_or_else(|| {
                    this.tabs
                        .iter()
                        .find(|tab| tab.diff_viewer == diff_viewer_ref)
                        .map(|tab| tab.effective_repo_path(cx))
                        .unwrap_or_else(|| project.read(cx).repo_path().to_path_buf())
                });
                let request = request.clone();
                let viewer = diff_viewer_ref.downgrade();
                cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                    let request_id = request.id;
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            rgitui_git::read_file_versions(
                                &repo_path,
                                std::path::Path::new(&request.path),
                                request.old.as_ref(),
                                Some(&request.new),
                                request.max_bytes,
                            )
                            .map_err(|error| format!("{error:#}"))
                        })
                        .await;
                    viewer
                        .update(cx, |viewer, cx| viewer.set_content(request_id, result, cx))
                        .ok();
                })
                .detach();
                return;
            }
            if let DiffViewerEvent::DiffChanged {
                path,
                commit_id,
                generation,
                refresh,
            } = event
            {
                let owning_tab = this
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.diff_viewer == diff_viewer_ref);
                let repo_path = if let Some(tab) = owning_tab {
                    if diff_change_shows_diff(tab.bottom_panel_mode, *refresh) {
                        tab.bottom_panel_mode = BottomPanelMode::Diff;
                    }
                    tab.effective_repo_path(cx)
                } else {
                    project.read(cx).repo_path().to_path_buf()
                };

                let key = ViewCacheKey {
                    repo_path,
                    file_path: path.clone(),
                    commit_id: commit_id.clone(),
                    diff_generation: *generation,
                };
                // Dropping the one it replaces cancels it.
                pending_prefetch.replace(schedule_blame_and_history_prefetch(
                    key,
                    caches.clone(),
                    diff_viewer_ref.clone(),
                    cx,
                ));
                cx.notify();
                return;
            }

            let file_path = diff_viewer_ref
                .read(cx)
                .file_path()
                .map(std::path::PathBuf::from);

            if let Some(path) = file_path {
                // Backstop: never honour a request the displayed source does not
                // offer. `stage_hunk_at` and friends resolve the hunk index
                // against the *working tree*, and apply/revert rewrite files on
                // disk, so a request that outlived the content it was raised over
                // would hit changes the user is not looking at.
                let requested = match event {
                    DiffViewerEvent::HunkStageRequested(_)
                    | DiffViewerEvent::LineStageRequested(_) => Some(DiffOperation::Stage),
                    DiffViewerEvent::HunkUnstageRequested(_)
                    | DiffViewerEvent::LineUnstageRequested(_) => Some(DiffOperation::Unstage),
                    DiffViewerEvent::WorktreePatchRequested { operation, .. } => Some(*operation),
                    DiffViewerEvent::ConflictResolutionRequested(_) => None,
                    DiffViewerEvent::DiffChanged { .. }
                    | DiffViewerEvent::NothingToActOn(_)
                    | DiffViewerEvent::ContentRequested(_)
                    | DiffViewerEvent::ReloadRequested { .. } => None,
                };
                if let Some(requested) = requested {
                    let rejection = diff_viewer_ref
                        .read(cx)
                        .source()
                        .reject_operation(requested);
                    if let Some(message) = rejection {
                        this.show_toast(message, ToastKind::Warning, cx);
                        return;
                    }
                }

                // Route the request through the tab that owns the emitting diff
                // viewer. Using the active tab here can target another worktree if
                // focus changes while an input event is being delivered.
                let worktree_path = this
                    .tabs
                    .iter()
                    .find(|tab| tab.diff_viewer == diff_viewer_ref)
                    .map(|tab| tab.effective_repo_path(cx))
                    .unwrap_or_else(|| this.effective_worktree_path(cx));
                match event {
                    DiffViewerEvent::HunkStageRequested(hunk_idx) => {
                        let idx = *hunk_idx;
                        project.update(cx, |proj, cx| {
                            proj.stage_hunk_at(&path, idx, &worktree_path, cx).detach();
                        });
                    }
                    DiffViewerEvent::HunkUnstageRequested(hunk_idx) => {
                        let idx = *hunk_idx;
                        project.update(cx, |proj, cx| {
                            proj.unstage_hunk_at(&path, idx, &worktree_path, cx)
                                .detach();
                        });
                    }
                    DiffViewerEvent::LineStageRequested(line_pairs) => {
                        let pairs = line_pairs.clone();
                        project.update(cx, |proj, cx| {
                            proj.stage_lines_at(&path, &pairs, &worktree_path, cx)
                                .detach();
                        });
                    }
                    DiffViewerEvent::LineUnstageRequested(line_pairs) => {
                        let pairs = line_pairs.clone();
                        project.update(cx, |proj, cx| {
                            proj.unstage_lines_at(&path, &pairs, &worktree_path, cx)
                                .detach();
                        });
                    }
                    DiffViewerEvent::WorktreePatchRequested { operation, scope } => {
                        // The patch is generated from the displayed source's tree
                        // pair, so applying a hunk of a comparison brings the
                        // other revision's content in rather than the index's.
                        let source = diff_viewer_ref.read(cx).source().patch_source();
                        let Some(source) = source else {
                            this.show_toast(
                                rgitui_i18n::t!("workspace.patch.no_revision"),
                                ToastKind::Warning,
                                cx,
                            );
                            return;
                        };
                        let Some(direction) = operation.patch_direction() else {
                            return;
                        };
                        let scope = scope.clone();
                        project.update(cx, |proj, cx| {
                            proj.patch_worktree_at(
                                &path,
                                source,
                                scope,
                                direction,
                                &worktree_path,
                                cx,
                            )
                            .detach();
                        });
                    }
                    DiffViewerEvent::ConflictResolutionRequested(resolution) => match resolution {
                        ConflictResolution::SaveMerged {
                            path: event_path,
                            content,
                            mode,
                            snapshot,
                        } => {
                            if std::path::Path::new(event_path) != path.as_path() {
                                return;
                            }
                            let event_path = event_path.clone();
                            let content = content.clone();
                            let snapshot = snapshot.clone();
                            project.update(cx, |project, cx| {
                                project
                                    .resolve_conflict_at(
                                        event_path,
                                        Some(content),
                                        *mode,
                                        snapshot,
                                        &worktree_path,
                                        cx,
                                    )
                                    .detach();
                            });
                        }
                        ConflictResolution::UseOurs {
                            path: event_path,
                            snapshot,
                        } => {
                            if std::path::Path::new(event_path) != path.as_path() {
                                return;
                            }
                            let event_path = event_path.clone();
                            let snapshot = snapshot.clone();
                            project.update(cx, |project, cx| {
                                project
                                    .accept_conflict_ours_at(
                                        event_path,
                                        snapshot,
                                        &worktree_path,
                                        cx,
                                    )
                                    .detach();
                            });
                        }
                        ConflictResolution::UseTheirs {
                            path: event_path,
                            snapshot,
                        } => {
                            if std::path::Path::new(event_path) != path.as_path() {
                                return;
                            }
                            let event_path = event_path.clone();
                            let snapshot = snapshot.clone();
                            project.update(cx, |project, cx| {
                                project
                                    .accept_conflict_theirs_at(
                                        event_path,
                                        snapshot,
                                        &worktree_path,
                                        cx,
                                    )
                                    .detach();
                            });
                        }
                        ConflictResolution::StageWorkingTree {
                            path: event_path,
                            snapshot,
                        } => {
                            if std::path::Path::new(event_path) != path.as_path() {
                                return;
                            }
                            let event_path = event_path.clone();
                            let snapshot = snapshot.clone();
                            project.update(cx, |project, cx| {
                                project
                                    .stage_conflict_worktree_at(
                                        event_path,
                                        snapshot,
                                        &worktree_path,
                                        cx,
                                    )
                                    .detach();
                            });
                        }
                        ConflictResolution::OpenInEditor { path: event_path } => {
                            if std::path::Path::new(event_path) != path.as_path() {
                                return;
                            }
                            let editor_command = cx
                                .global::<rgitui_settings::SettingsState>()
                                .settings()
                                .editor_command
                                .clone();
                            super::layout::open_editor(
                                &worktree_path.join(event_path),
                                &editor_command,
                            );
                        }
                    },
                    DiffViewerEvent::DiffChanged { .. }
                    | DiffViewerEvent::NothingToActOn(_)
                    | DiffViewerEvent::ContentRequested(_)
                    | DiffViewerEvent::ReloadRequested { .. } => {}
                }
            }
        }
    })
    .detach();
}

/// How long a diff has to stay on screen before its blame and history are
/// prefetched.
///
/// Each prefetch is a `git blame` and a `git log` for the file, tens of
/// milliseconds of CPU apiece and longer on big files, and each holds a
/// background thread while it waits on the process. Prefetching every diff
/// meant holding an arrow key in the graph started two processes per keystroke
/// for commits the user had already moved past, queued ahead of the diff they
/// were waiting for. Key repeat is well under this, so only the commit the
/// cursor stops on pays; the Blame and History tabs stay in their "loading"
/// state for the extra moment.
const BLAME_HISTORY_PREFETCH_SETTLE: std::time::Duration = std::time::Duration::from_millis(250);

/// Whether a new diff in the viewer takes the bottom panel back to the diff.
///
/// Opening another file, or the same file from another source, is a new
/// subject, so Blame and History give way to its diff. A refresh of the file
/// already on screen is not: switching then threw the user out of the blame
/// they were reading every time the file was saved. The open view is brought
/// up to date in place instead, once the refreshed blame and history are ready
/// (see `Workspace::show_refreshed_file_views`).
fn diff_change_shows_diff(mode: BottomPanelMode, refresh: bool) -> bool {
    !refresh && matches!(mode, BottomPanelMode::Blame | BottomPanelMode::FileHistory)
}

/// Prefetch blame and history for `key` once the diff has settled on it.
///
/// Returns the waiting task; dropping it before the delay runs out cancels the
/// prefetch. A key already cached (or being computed) needs no wait, and the
/// prefetch is skipped if the diff viewer has moved to something else by the
/// time the delay is up.
fn schedule_blame_and_history_prefetch(
    key: ViewCacheKey,
    caches: ViewCaches,
    diff_viewer: Entity<DiffViewer>,
    cx: &mut Context<Workspace>,
) -> gpui::Task<()> {
    fn cached<T>(
        cache: &Mutex<crate::cache::LruCache<ViewCacheKey, T>>,
        key: &ViewCacheKey,
    ) -> bool {
        cache.lock().is_ok_and(|cache| cache.contains(key))
    }
    if cached(&caches.blame, &key) && cached(&caches.history, &key) {
        return gpui::Task::ready(());
    }

    cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
        cx.background_executor()
            .timer(BLAME_HISTORY_PREFETCH_SETTLE)
            .await;
        this.update(cx, |workspace, cx| {
            let still_shown = workspace
                .tabs
                .iter()
                .find(|tab| tab.diff_viewer == diff_viewer)
                .and_then(|tab| tab.current_view_cache_key(cx))
                .is_some_and(|current| current == key);
            if still_shown {
                Workspace::prefetch_blame_and_history(key, caches, cx);
                cx.notify();
            }
        })
        .ok();
    })
}

pub(super) fn subscribe_commit_panel(
    cx: &mut Context<Workspace>,
    project: &Entity<GitProject>,
    ai: &Entity<AiGenerator>,
    commit_panel: &Entity<CommitPanel>,
) {
    let project = project.clone();
    let ai = ai.clone();
    let commit_panel_ref = commit_panel.clone();

    cx.subscribe(commit_panel, {
        move |this, _cp, event: &CommitPanelEvent, cx| match event {
            CommitPanelEvent::CommitRequested {
                message,
                amend,
                skip_hooks,
            } => {
                let worktree_path = this.effective_worktree_path(cx);
                // Capture the pre-commit HEAD of the worktree the commit targets
                // (not the main repo's log, which may be a different branch) so a
                // later undo soft-resets the branch the commit was actually made on.
                let previous_head_oid = project
                    .read(cx)
                    .head_oid_at(&worktree_path)
                    .map(|o| o.to_string());
                let msg = message.clone();
                let is_amend = *amend;
                let options = rgitui_git::CommitOptions {
                    amend: is_amend,
                    skip_hooks: *skip_hooks,
                };
                let commit = project.update(cx, |proj, cx| {
                    proj.commit_at(&msg, options, &worktree_path, cx)
                });
                commit_panel_ref.update(cx, |cp, cx| {
                    cp.set_message(String::new(), cx);
                });
                // The panel cleared itself when the commit was requested; if
                // the commit fails, give the message back rather than losing it.
                let panel = commit_panel_ref.downgrade();
                let failed_message = msg.clone();
                cx.spawn(async move |_, cx: &mut gpui::AsyncApp| {
                    if commit.await.is_err() {
                        panel
                            .update(cx, |cp, cx| {
                                cp.restore_failed_message(failed_message, is_amend, cx)
                            })
                            .ok();
                    }
                })
                .detach();
                if !is_amend {
                    if let Some(oid_hex) = previous_head_oid {
                        this.push_undo(
                            msg!("workspace.undo.label.commit"),
                            UndoAction::SoftResetHead(oid_hex),
                            cx,
                        );
                    }
                }
            }
            CommitPanelEvent::AmendRequested => {
                let worktree_path = this.effective_worktree_path(cx);
                if let Some(message) = head_message(&project, &worktree_path, cx) {
                    commit_panel_ref.update(cx, |cp, cx| cp.prefill_amend_message(message, cx));
                }
            }
            CommitPanelEvent::GenerateAiMessage => {
                start_ai_generation(this, &project, &ai, CommitAiRequest::Generate, cx);
            }
            CommitPanelEvent::RegenerateAiMessage { style } => {
                start_ai_generation(this, &project, &ai, CommitAiRequest::Regenerate(*style), cx);
            }
            CommitPanelEvent::SuggestAiAlternatives => {
                start_ai_generation(this, &project, &ai, CommitAiRequest::Alternatives, cx);
            }
            CommitPanelEvent::CancelAiMessage => {
                ai.update(cx, |generator, cx| generator.cancel(cx));
            }
            CommitPanelEvent::OpenAiSettings => {
                this.open_ai_settings(cx);
            }
            CommitPanelEvent::CollapsedChanged => cx.notify(),
        }
    })
    .detach();
}

/// The message of the commit HEAD points at in `worktree_path`.
///
/// Read from the loaded snapshot rather than the repository, so ticking a
/// checkbox never touches the disk on the UI thread.
fn head_message(
    project: &Entity<GitProject>,
    worktree_path: &std::path::Path,
    cx: &gpui::App,
) -> Option<String> {
    let proj = project.read(cx);
    let head_oid = proj
        .worktree_at(worktree_path)
        .and_then(|worktree| worktree.head_oid);
    proj.recent_commits()
        .iter()
        .find(|commit| match head_oid {
            Some(oid) => commit.oid == oid,
            None => commit.refs.contains(&rgitui_git::RefLabel::Head),
        })
        .map(|commit| commit.message.clone())
}

/// What the commit panel asked the AI for.
#[derive(Debug, Clone, Copy)]
pub(super) enum CommitAiRequest {
    /// The button, Ctrl+G or the command palette.
    Generate,
    /// Regenerate, optionally in a different style for this request only.
    Regenerate(Option<rgitui_ai::CommitStyle>),
    /// Three alternatives to choose from.
    Alternatives,
}

/// Start a generation for the active tab.
///
/// The one place a request is built, so the button, Ctrl+G and the command
/// palette cannot disagree about the guards. Previously only the button
/// checked `ai.enabled` and `has_api_key`, so Ctrl+G with AI turned off still
/// fired a full request and spent tokens.
///
/// A regenerate or a request for alternatives is the user asking again on
/// purpose, so it skips the cooldown that stops a double press.
pub(super) fn start_ai_generation(
    workspace: &mut Workspace,
    project: &Entity<GitProject>,
    ai: &Entity<AiGenerator>,
    request: CommitAiRequest,
    cx: &mut Context<Workspace>,
) {
    let Some(tab) = workspace.tabs.get(workspace.active_tab) else {
        return;
    };
    let commit_panel = tab.commit_panel.clone();
    let amend = commit_panel.read(cx).is_amending();

    let settings_state = cx.global::<rgitui_settings::SettingsState>();
    let settings = settings_state.settings();
    let blocker = crate::commit_panel::ai_blocker(
        settings.ai.enabled,
        rgitui_ai::ai_credentials_ready(&settings.ai, settings_state.has_ai_api_key()),
        commit_panel.read(cx).staged_count(),
        amend,
    );
    let use_tools = settings.ai.use_tools;

    match blocker {
        Some(crate::commit_panel::AiBlocker::NothingStaged) => {
            workspace.set_status_message(msg!("workspace.ai.nothing_staged"), cx);
            return;
        }
        Some(blocker) => {
            // Both remaining cases are one click from fixed, so say so and
            // offer the click rather than only reporting the problem.
            let handle = cx.entity().downgrade();
            workspace.show_toast_with_action(
                blocker.tooltip(),
                ToastKind::Warning,
                rgitui_i18n::t!("workspace.ai.open_settings").to_string(),
                move |_event, _window, cx| {
                    handle.update(cx, |this, cx| this.open_ai_settings(cx)).ok();
                },
                cx,
            );
            return;
        }
        None => {}
    }

    // Describe the checkout the commit will land in. Reading the main
    // repository here made "generate message" summarise the main checkout's
    // staged changes while the commit went to the worktree.
    let repo_path = workspace.effective_worktree_path(cx);
    // An amend replaces HEAD, so the model sees HEAD's parent against the
    // index — the old commit and the fix-up together — and the message it
    // already has, to improve rather than start over.
    let (base, existing_message) = if amend {
        (
            rgitui_git::PromptDiffBase::HeadParent,
            head_message(project, &repo_path, cx),
        )
    } else {
        (rgitui_git::PromptDiffBase::Head, None)
    };
    let (style_override, alternatives, bypass_cooldown) = match request {
        CommitAiRequest::Generate => (None, false, false),
        CommitAiRequest::Regenerate(style) => (style, false, true),
        CommitAiRequest::Alternatives => (None, true, true),
    };
    let ai_entity = ai.clone();
    let diff_repo_path = repo_path.clone();

    let target_panel = commit_panel.downgrade();
    cx.spawn(async move |workspace, cx: &mut gpui::AsyncApp| {
        let files = cx
            .background_executor()
            .spawn(async move {
                rgitui_git::compute_prompt_diff(&diff_repo_path, base).unwrap_or_else(|error| {
                    log::warn!("Couldn't read the staged change for the AI prompt: {error}");
                    Vec::new()
                })
            })
            .await;
        cx.update(|cx| {
            let started = ai_entity.update(cx, |generator, cx| {
                // The generator owns the in-flight and cooldown guards and
                // returns `None` when it refuses, emitting its own event; the
                // panel's spinner is driven by `GenerationStarted`, so nothing
                // here needs to pre-set it.
                generator.generate(
                    rgitui_ai::AiRequest {
                        task: rgitui_ai::AiTask::Commit(rgitui_ai::CommitTask {
                            files,
                            existing_message,
                            style_override,
                            alternatives,
                        }),
                        repo_path,
                        use_tools,
                        bypass_cooldown,
                    },
                    cx,
                )
            });
            if let Some(id) = started {
                // Emitted events are queued and delivered when this update
                // cycle ends, so the subscription still sees this target when
                // `GenerationStarted` arrives.
                register_ai_target(&workspace, id.sequence, target_panel, cx);
            }
        });
    })
    .detach();
}

/// Record which panel the generation just dispatched belongs to.
fn register_ai_target(
    workspace: &gpui::WeakEntity<Workspace>,
    sequence: u64,
    panel: gpui::WeakEntity<CommitPanel>,
    cx: &mut gpui::App,
) {
    workspace
        .update(cx, |workspace, _cx| {
            workspace.operations.ai_target = Some(AiGenerationTarget { sequence, panel });
        })
        .ok();
}

pub(super) fn subscribe_toolbar(
    cx: &mut Context<Workspace>,
    project: &Entity<GitProject>,
    toolbar: &Entity<Toolbar>,
) {
    let _project = project.clone();

    cx.subscribe(toolbar, {
        move |this, _toolbar, event: &ToolbarEvent, cx| match event {
            ToolbarEvent::Fetch => {
                let worktree_path = this.effective_worktree_path(cx);
                _project.update(cx, |proj, cx| {
                    proj.fetch_default_at(&worktree_path, cx).detach();
                });
            }
            ToolbarEvent::Pull => {
                let local_changes = Workspace::pull_local_changes_setting(cx);
                let worktree_path = this.effective_worktree_path(cx);
                _project.update(cx, |proj, cx| {
                    proj.pull_default_at(local_changes, &worktree_path, cx)
                        .detach();
                });
            }
            ToolbarEvent::Push => {
                let worktree_path = this.effective_worktree_path(cx);
                _project.update(cx, |proj, cx| {
                    proj.push_default_at(false, &worktree_path, cx).detach();
                });
            }
            ToolbarEvent::StashSave => {
                this.dialogs.stash_save_dialog.update(cx, |d, cx| {
                    d.show_visible(cx);
                });
            }
            ToolbarEvent::StashPop => {
                let worktree_path = this.effective_worktree_path(cx);
                _project.update(cx, |proj, cx| {
                    proj.stash_pop_at(0, &worktree_path, cx).detach();
                });
            }
            ToolbarEvent::Branch => {
                let taken = this.local_branch_names(cx);
                this.dialogs.branch_dialog.update(cx, |bd, cx| {
                    bd.show_visible(None, taken, cx);
                });
            }
            ToolbarEvent::Refresh => {
                _project.update(cx, |proj, cx| {
                    proj.refresh(cx).detach();
                });
            }
            ToolbarEvent::Settings => {
                this.open_or_focus_settings(cx);
            }
            ToolbarEvent::Search => {
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    tab.graph.update(cx, |g, cx| {
                        g.toggle_search(cx);
                    });
                }
            }
            ToolbarEvent::OpenFileExplorer => {
                let repo_path = this.effective_worktree_path(cx);
                super::layout::open_file_explorer(&repo_path);
            }
            ToolbarEvent::OpenTerminal => {
                let repo_path = this.effective_worktree_path(cx);
                let terminal_cmd = cx
                    .global::<rgitui_settings::SettingsState>()
                    .settings()
                    .terminal_command
                    .clone();
                super::layout::open_terminal(&repo_path, &terminal_cmd);
            }
            ToolbarEvent::OpenEditor => {
                let repo_path = this.effective_worktree_path(cx);
                let editor_cmd = cx
                    .global::<rgitui_settings::SettingsState>()
                    .settings()
                    .editor_command
                    .clone();
                super::layout::open_editor(&repo_path, &editor_cmd);
            }
            ToolbarEvent::CreatePr => {
                this.open_create_pr_dialog(cx);
            }
            ToolbarEvent::ViewPr(number) => this.show_pull_request(*number, cx),
        }
    })
    .detach();
}

pub(super) fn subscribe_blame_view(
    cx: &mut Context<Workspace>,
    blame_view: &Entity<BlameView>,
    graph: &Entity<GraphView>,
) {
    let graph = graph.clone();

    cx.subscribe(blame_view, {
        move |this, _bv, event: &BlameViewEvent, cx| match event {
            BlameViewEvent::CommitSelected(oid_str) => {
                if let Ok(oid) = git2::Oid::from_str(oid_str) {
                    graph.update(cx, |g, cx| {
                        g.scroll_to_commit(oid, cx);
                    });
                }
            }
            BlameViewEvent::Dismissed | BlameViewEvent::SwitchToDiff => {
                if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                    tab.bottom_panel_mode = BottomPanelMode::Diff;
                    cx.notify();
                }
            }
            BlameViewEvent::SwitchToHistory => {
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    let tab = tab.clone();
                    this.execute_command(crate::CommandId::FileHistory, cx);
                    let _ = tab;
                }
            }
        }
    })
    .detach();
}

pub(super) fn subscribe_file_history_view(
    cx: &mut Context<Workspace>,
    file_history_view: &Entity<FileHistoryView>,
    graph: &Entity<GraphView>,
) {
    let graph = graph.clone();

    cx.subscribe(file_history_view, {
        move |this, _fv, event: &FileHistoryViewEvent, cx| match event {
            FileHistoryViewEvent::CommitSelected(oid_str) => {
                if let Ok(oid) = git2::Oid::from_str(oid_str) {
                    graph.update(cx, |g, cx| {
                        g.scroll_to_commit(oid, cx);
                    });
                }
            }
            FileHistoryViewEvent::Dismissed | FileHistoryViewEvent::SwitchToDiff => {
                if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                    tab.bottom_panel_mode = BottomPanelMode::Diff;
                    cx.notify();
                }
            }
            FileHistoryViewEvent::SwitchToBlame => {
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    let tab = tab.clone();
                    this.execute_command(crate::CommandId::Blame, cx);
                    let _ = tab;
                }
            }
        }
    })
    .detach();
}

pub(super) fn subscribe_reflog_view(
    cx: &mut Context<Workspace>,
    project: &Entity<GitProject>,
    reflog_view: &Entity<ReflogView>,
    graph: &Entity<GraphView>,
) {
    let graph = graph.clone();
    let project = project.clone();

    cx.subscribe(reflog_view, {
        move |this, _rv, event: &ReflogViewEvent, cx| match event {
            ReflogViewEvent::CommitSelected(oid_str) => {
                if let Ok(oid) = git2::Oid::from_str(oid_str) {
                    graph.update(cx, |g, cx| {
                        g.scroll_to_commit(oid, cx);
                    });
                }
            }
            ReflogViewEvent::Dismissed => {
                if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                    tab.bottom_panel_mode = BottomPanelMode::Diff;
                    cx.notify();
                }
            }
            ReflogViewEvent::CheckoutCommit(oid) => {
                if let Ok(git_oid) = git2::Oid::from_str(oid) {
                    let worktree_path = this.effective_worktree_path(cx);
                    project.update(cx, |proj, cx| {
                        proj.checkout_commit_at(git_oid, &worktree_path, cx)
                            .detach();
                    });
                }
            }
            ReflogViewEvent::CopyOID(oid) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(oid.clone()));
                let short = &oid[..7.min(oid.len())];
                this.show_toast(
                    rgitui_i18n::t!("graph.copied.sha", sha = short.to_string()),
                    ToastKind::Success,
                    cx,
                );
            }
            ReflogViewEvent::ResetHard(oid) => {
                this.dialogs.confirm_dialog.update(cx, |cd, cx| {
                    cd.show_visible(ConfirmAction::ResetHard(oid.clone()), cx);
                });
            }
            ReflogViewEvent::ResetSoft(oid) => {
                this.dialogs.confirm_dialog.update(cx, |cd, cx| {
                    cd.show_visible(ConfirmAction::ResetSoft(oid.clone()), cx);
                });
            }
        }
    })
    .detach();
}

pub(super) fn subscribe_submodule_view(
    cx: &mut Context<Workspace>,
    submodule_view: &Entity<SubmoduleView>,
    project: &Entity<GitProject>,
) {
    let project = project.clone();
    let submodule_view = submodule_view.clone();

    cx.subscribe(&submodule_view, {
        move |this, _sv, event: &SubmoduleViewEvent, cx| match event {
            SubmoduleViewEvent::InitSubmodule(name) => {
                let name = name.clone();
                project.update(cx, |proj, cx| {
                    proj.submodule_init_async(name.clone(), cx).detach();
                });
            }
            SubmoduleViewEvent::UpdateSubmodule(name) => {
                let name = name.clone();
                project.update(cx, |proj, cx| {
                    proj.submodule_update_async(name.clone(), true, cx).detach();
                });
            }
            SubmoduleViewEvent::InitAll => {
                project.update(cx, |proj, cx| {
                    proj.submodule_init_all_async(cx).detach();
                });
            }
            SubmoduleViewEvent::UpdateAll => {
                project.update(cx, |proj, cx| {
                    proj.submodule_update_all_async(true, cx).detach();
                });
            }
            SubmoduleViewEvent::Dismissed => {
                if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                    tab.bottom_panel_mode = BottomPanelMode::Diff;
                    cx.notify();
                }
            }
        }
    })
    .detach();
}

pub(super) fn subscribe_bisect_view(
    cx: &mut Context<Workspace>,
    project: &Entity<GitProject>,
    bisect_view: &Entity<BisectView>,
    graph: &Entity<GraphView>,
) {
    let graph = graph.clone();
    let project = project.clone();

    cx.subscribe(bisect_view, {
        move |this, _bv, event: &BisectViewEvent, cx| match event {
            BisectViewEvent::CommitSelected(oid_str) => {
                if let Ok(oid) = git2::Oid::from_str(oid_str) {
                    graph.update(cx, |g, cx| {
                        g.scroll_to_commit(oid, cx);
                    });
                }
            }
            BisectViewEvent::Dismissed => {
                if let Some(tab) = this.tabs.get_mut(this.active_tab) {
                    tab.bottom_panel_mode = BottomPanelMode::Diff;
                    cx.notify();
                }
            }
            BisectViewEvent::CopyOID(oid) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(oid.clone()));
                let short = &oid[..7.min(oid.len())];
                this.show_toast(
                    rgitui_i18n::t!("graph.copied.sha", sha = short),
                    ToastKind::Success,
                    cx,
                );
            }
            BisectViewEvent::Good(oid) => {
                if let Ok(git_oid) = git2::Oid::from_str(oid) {
                    project.update(cx, |proj, cx| {
                        proj.bisect_good(Some(git_oid), cx).detach();
                    });
                    this.show_toast(
                        rgitui_i18n::t!(
                            "workspace.bisect.marked_good",
                            commit = &oid[..7.min(oid.len())]
                        ),
                        ToastKind::Success,
                        cx,
                    );
                }
            }
            BisectViewEvent::Bad(oid) => {
                if let Ok(git_oid) = git2::Oid::from_str(oid) {
                    project.update(cx, |proj, cx| {
                        proj.bisect_bad(Some(git_oid), cx).detach();
                    });
                    this.show_toast(
                        rgitui_i18n::t!(
                            "workspace.bisect.marked_bad",
                            commit = &oid[..7.min(oid.len())]
                        ),
                        ToastKind::Success,
                        cx,
                    );
                }
            }
            BisectViewEvent::Skip(oid) => {
                if let Ok(git_oid) = git2::Oid::from_str(oid) {
                    project.update(cx, |proj, cx| {
                        proj.bisect_skip(Some(git_oid), cx).detach();
                    });
                    this.show_toast(
                        rgitui_i18n::t!(
                            "workspace.bisect.skipped",
                            commit = &oid[..7.min(oid.len())]
                        ),
                        ToastKind::Success,
                        cx,
                    );
                }
            }
        }
    })
    .detach();
}

pub(super) fn subscribe_repo_clone_dialog(
    cx: &mut Context<Workspace>,
    repo_clone_dialog: &Entity<RepoCloneDialog>,
) {
    cx.subscribe(
        repo_clone_dialog,
        |this, _cd, event: &RepoCloneEvent, cx| match event {
            RepoCloneEvent::CloneRepo { url, path } => {
                let url = url.clone();
                let path = path.clone();
                // The home screen also exposes Clone, so create a short-lived
                // project entity when there is no active repository to own the
                // operation. It is kept alive until the clone task completes.
                let project = this
                    .tabs
                    .get(this.active_tab)
                    .map(|tab| tab.project.clone())
                    .unwrap_or_else(|| cx.new(|_| rgitui_git::GitProject::empty_at(path.clone())));
                this.show_toast(
                    rgitui_i18n::t!("workspace.clone.started", url = url, path = path.display()),
                    ToastKind::Info,
                    cx,
                );
                let dialog = this.dialogs.repo_clone_dialog.clone();
                let task = project.update(cx, |proj, cx| proj.clone_repo(&url, &path, cx));
                cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
                    let _project_keepalive = project;
                    let outcome = match task.await {
                        Ok(()) => cx
                            .update(|cx| {
                                this.update(cx, |this, cx| {
                                    this.open_repo(path.clone(), cx)?;
                                    this.refresh_active_tab(cx);
                                    Ok::<(), anyhow::Error>(())
                                })
                            })
                            .map_err(|error| anyhow::anyhow!(error.to_string()))
                            .and_then(|result| result),
                        Err(error) => Err(error),
                    };
                    cx.update(|cx| {
                        dialog.update(cx, |d, cx| {
                            d.on_clone_finished(outcome.map_err(|e| e.to_string()), cx);
                        });
                    });
                })
                .detach();
            }
            RepoCloneEvent::Dismissed => {}
        },
    )
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{diff_change_shows_diff, extract_stash_summary, DiffPrefetchScheduler};
    use crate::workspace::BottomPanelMode;
    use rgitui_settings::DiffContentOptions;

    #[test]
    fn only_a_new_file_takes_blame_or_history_back_to_the_diff() {
        for mode in [BottomPanelMode::Blame, BottomPanelMode::FileHistory] {
            assert!(diff_change_shows_diff(mode, false), "{mode:?}: new file");
            assert!(!diff_change_shows_diff(mode, true), "{mode:?}: refresh");
        }
        for mode in [
            BottomPanelMode::Diff,
            BottomPanelMode::Reflog,
            BottomPanelMode::GlobalSearch,
        ] {
            assert!(!diff_change_shows_diff(mode, false), "{mode:?}");
        }
    }

    use super::CommitDiffKey;
    use crate::cache::LruCache;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    #[test]
    fn diff_prefetch_reservation_is_singleflight() {
        let cache = Arc::new(Mutex::new(LruCache::new(4)));
        let scheduler = DiffPrefetchScheduler::new(cache);
        let options = DiffContentOptions::default();
        let first = CommitDiffKey {
            oid: git2::Oid::from_bytes(&[1; 20]).unwrap(),
            options,
        };
        let second = CommitDiffKey {
            oid: git2::Oid::from_bytes(&[2; 20]).unwrap(),
            options,
        };

        assert!(scheduler.reserve(PathBuf::from("repo"), vec![first, first]));
        assert!(!scheduler.reserve(PathBuf::from("repo"), vec![first, second]));

        let state = scheduler.state.lock().unwrap();
        assert!(state.running);
        assert_eq!(state.pending.len(), 2);
        assert_eq!(state.scheduled.len(), 2);
    }

    #[test]
    fn a_commit_diff_cached_under_other_options_is_not_reused() {
        let cache = Arc::new(Mutex::new(LruCache::new(4)));
        let scheduler = DiffPrefetchScheduler::new(Arc::clone(&cache));
        let oid = git2::Oid::from_bytes(&[3; 20]).unwrap();
        let default = DiffContentOptions::default();
        let ignoring = DiffContentOptions {
            ignore_whitespace: rgitui_settings::IgnoreWhitespace::All,
            ..default
        };
        cache.lock().unwrap().insert(
            CommitDiffKey {
                oid,
                options: default,
            },
            Arc::new(rgitui_git::CommitDiff {
                files: Vec::new(),
                total_additions: 0,
                total_deletions: 0,
            }),
        );
        assert!(cache
            .lock()
            .unwrap()
            .get(&CommitDiffKey {
                oid,
                options: ignoring
            })
            .is_none());
        // The commit is fetched again under the new options.
        assert!(scheduler.reserve(
            PathBuf::from("repo"),
            vec![CommitDiffKey {
                oid,
                options: ignoring
            }]
        ));
        assert!(!scheduler.reserve(
            PathBuf::from("repo"),
            vec![CommitDiffKey {
                oid,
                options: default
            }]
        ));
    }

    #[test]
    fn test_extract_stash_summary_wip_with_subject() {
        let msg = "WIP on main: abc1234 last commit on main";
        assert_eq!(extract_stash_summary(msg), "last commit on main");
    }

    #[test]
    fn test_extract_stash_summary_on_with_subject() {
        // "On branch: <sha> <subject>" — real SHA (7 hex chars) followed by subject.
        let msg = "On feature: abc1234 WIP";
        assert_eq!(extract_stash_summary(msg), "WIP");
    }

    #[test]
    fn test_extract_stash_summary_no_subject_just_branch() {
        let msg = "On main: ghi9012";
        assert_eq!(extract_stash_summary(msg), "main");
    }

    #[test]
    fn test_extract_stash_summary_wip_no_subject() {
        let msg = "WIP on main: abc1234";
        assert_eq!(extract_stash_summary(msg), "main");
    }

    #[test]
    fn test_extract_stash_summary_custom_message() {
        let msg = "my important stash";
        assert_eq!(extract_stash_summary(msg), "my important stash");
    }

    #[test]
    fn test_extract_stash_summary_multiline() {
        let msg = "WIP on main: abc1234 my subject\n\nChanges:\n  file.txt";
        assert_eq!(extract_stash_summary(msg), "my subject");
    }

    #[test]
    fn test_extract_stash_summary_empty() {
        assert_eq!(extract_stash_summary(""), "Stash");
    }

    #[test]
    fn test_extract_stash_summary_whitespace_only() {
        assert_eq!(extract_stash_summary("   \n   "), "Stash");
    }

    #[test]
    fn test_extract_stash_summary_strips_sha_long_form() {
        // When after_colon starts with non-hex (e.g. "<sha><space><subject>" doesn't match
        // our pattern), fall back to using remaining as subject.
        let msg = "On main: abc1234d my subject";
        assert_eq!(extract_stash_summary(msg), "abc1234d my subject");
    }
}
