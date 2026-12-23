//! Staging, unstaging and discarding part of a file's diff.
//!
//! A request carries the diff the user was looking at together with the hunks
//! or lines picked from it. The background task computes the diff again and
//! finds each picked hunk in it by its content, so a request that waited behind
//! another one, or outlived an edit on disk, acts on what was picked or is
//! refused; a hunk's number alone may by then name another hunk.
//!
//! The new content is rebuilt from the bytes of the side being changed with
//! [`rewrite_side`], as applying and reverting do, rather than written as a
//! patch for libgit2 to fit: unselected changes simply stay as they are on that
//! side, and nothing is decoded. A request writes the index once, however many
//! hunks it covers.

use super::diff::{diff_line, diff_of_file, entries_of_file, head_tree};
use super::messages::{error, error_message};
use super::worktree_patch::{
    clean_worktree_bytes, permissions_for_new_file, read_worktree_file_state,
    replace_file_if_unchanged, rewrite_side, run_mutation_then_refresh, smudge_canonical_bytes,
    snapshots_fit_undo_stack, split_keeping_terminators, validate_relative_file_path, ScopedLine,
    SelectedLines, WorktreeFileSnapshot, WorktreeFileState, WorktreePatchDirection,
    WORKTREE_MUTATION_LOCK,
};
use super::{GitProject, GitProjectEvent, RefreshData};
use crate::types::{DiffHunk, DiffLine, FileDiff, GitOperationKind};
use anyhow::{Context as _, Result};
use git2::{
    AttrCheckFlags, FileMode, Index, IndexEntry, IndexEntryExtendedFlag, IndexTime, Oid, Repository,
};
use gpui::{AsyncApp, Context, Task, WeakEntity};
use rgitui_i18n::{msg, msgp, Message};
use rgitui_settings::DiffContentOptions;
use std::path::Path;
use std::sync::Arc;

/// What to do with the picked part of a working-tree or index diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PartialAction {
    /// Bring it from the working tree into the index.
    Stage,
    /// Take it back out of the index.
    Unstage,
    /// Take it out of the file on disk, back to what the index holds.
    Discard,
}

/// The part of a displayed diff an action covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSelection {
    /// Whole hunks, by their position in the diff.
    Hunks(Vec<usize>),
    /// Changed lines, as `(old, new)` line numbers of the diff: an addition is
    /// `(None, Some(n))` and a deletion `(Some(n), None)`.
    Lines(Vec<(Option<usize>, Option<usize>)>),
}

/// A request to stage, unstage or discard part of a file's diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialChange {
    pub action: PartialAction,
    /// The diff the selection was made in: the index's for
    /// [`PartialAction::Unstage`], the working tree's otherwise.
    pub displayed: Arc<FileDiff>,
    /// The options `displayed` was computed under.
    pub options: DiffContentOptions,
    pub selection: DiffSelection,
}

/// What the operation says while it runs, once it is done and when it failed.
struct Phrases {
    running: Message,
    done: Message,
    failed: Message,
}

impl PartialChange {
    fn kind(&self) -> GitOperationKind {
        match self.action {
            PartialAction::Stage => GitOperationKind::Stage,
            PartialAction::Unstage => GitOperationKind::Unstage,
            PartialAction::Discard => GitOperationKind::Discard,
        }
    }

    fn phrases(&self) -> Phrases {
        let path = || self.displayed.path.display().to_string();
        match (self.action, &self.selection) {
            (PartialAction::Stage, DiffSelection::Hunks(hunks)) => match hunks.as_slice() {
                [hunk] => Phrases {
                    running: msg!("git.stage_hunk.running", hunk = hunk + 1, path = path()),
                    done: msg!("git.stage_hunk.done", hunk = hunk + 1, path = path()),
                    failed: msg!("git.stage_hunk.failed"),
                },
                hunks => Phrases {
                    running: msgp!("git.stage_hunks.running", hunks.len(), path = path()),
                    done: msgp!("git.stage_hunks.done", hunks.len(), path = path()),
                    failed: msg!("git.stage_hunk.failed"),
                },
            },
            (PartialAction::Stage, DiffSelection::Lines(lines)) => Phrases {
                running: msgp!("git.stage_lines.running", lines.len(), path = path()),
                done: msgp!("git.stage_lines.done", lines.len(), path = path()),
                failed: msg!("git.stage_lines.failed"),
            },
            (PartialAction::Unstage, DiffSelection::Hunks(hunks)) => match hunks.as_slice() {
                [hunk] => Phrases {
                    running: msg!("git.unstage_hunk.running", hunk = hunk + 1, path = path()),
                    done: msg!("git.unstage_hunk.done", hunk = hunk + 1, path = path()),
                    failed: msg!("git.unstage_hunk.failed"),
                },
                hunks => Phrases {
                    running: msgp!("git.unstage_hunks.running", hunks.len(), path = path()),
                    done: msgp!("git.unstage_hunks.done", hunks.len(), path = path()),
                    failed: msg!("git.unstage_hunk.failed"),
                },
            },
            (PartialAction::Unstage, DiffSelection::Lines(lines)) => Phrases {
                running: msgp!("git.unstage_lines.running", lines.len(), path = path()),
                done: msgp!("git.unstage_lines.done", lines.len(), path = path()),
                failed: msg!("git.unstage_lines.failed"),
            },
            (PartialAction::Discard, DiffSelection::Hunks(hunks)) => match hunks.as_slice() {
                [hunk] => Phrases {
                    running: msg!("git.discard_hunk.running", hunk = hunk + 1, path = path()),
                    done: msg!("git.discard_hunk.done", hunk = hunk + 1, path = path()),
                    failed: msg!("git.discard_hunk.failed"),
                },
                hunks => Phrases {
                    running: msgp!("git.discard_hunks.running", hunks.len(), path = path()),
                    done: msgp!("git.discard_hunks.done", hunks.len(), path = path()),
                    failed: msg!("git.discard_hunk.failed"),
                },
            },
            (PartialAction::Discard, DiffSelection::Lines(lines)) => Phrases {
                running: msgp!("git.discard_lines.running", lines.len(), path = path()),
                done: msgp!("git.discard_lines.done", lines.len(), path = path()),
                failed: msg!("git.discard_lines.failed"),
            },
        }
    }
}

// ── Finding the selection in the current diff ─────────────────────────────────

/// A hunk of the diff as it is now: its lines as the viewer would show them,
/// to recognise a displayed hunk by, and as [`rewrite_side`] takes them.
struct CurrentHunk {
    old_start: usize,
    new_start: usize,
    shown: Vec<DiffLine>,
    lines: Vec<ScopedLine>,
}

fn current_hunks(diff: &git2::Diff, path: &Path) -> Result<Vec<CurrentHunk>> {
    let of_file = entries_of_file(diff, path);
    let mut hunks = Vec::new();
    for (delta_index, delta) in diff.deltas().enumerate() {
        if !of_file(&delta) {
            continue;
        }
        let Some(patch) = git2::Patch::from_diff(diff, delta_index)? else {
            continue;
        };
        for hunk_index in 0..patch.num_hunks() {
            let (hunk, line_count) = patch.hunk(hunk_index)?;
            let mut shown = Vec::with_capacity(line_count);
            let mut lines = Vec::with_capacity(line_count);
            for line_index in 0..line_count {
                let line = patch.line_in_hunk(hunk_index, line_index)?;
                shown.extend(diff_line(&line));
                let old = line.old_lineno().map(|number| number as usize);
                let new = line.new_lineno().map(|number| number as usize);
                lines.extend(match (line.origin(), old, new) {
                    (' ', Some(old_lineno), Some(new_lineno)) => Some(ScopedLine::Context {
                        old_lineno,
                        new_lineno,
                    }),
                    ('+', _, Some(new_lineno)) => Some(ScopedLine::Addition {
                        new_lineno,
                        text: line.content().to_vec(),
                    }),
                    ('-', Some(old_lineno), _) => Some(ScopedLine::Deletion {
                        old_lineno,
                        text: line.content().to_vec(),
                    }),
                    // The no-newline notes: the line before already lacks its
                    // terminator.
                    _ => None,
                });
            }
            hunks.push(CurrentHunk {
                old_start: hunk.old_start() as usize,
                new_start: hunk.new_start() as usize,
                shown,
                lines,
            });
        }
    }
    Ok(hunks)
}

/// The `(old, new)` line numbers of `lines` in a hunk that starts at
/// `old_start` and `new_start`, one pair per line. A changed line has only its
/// own side's, and a no-newline note has neither.
fn line_numbers(
    old_start: usize,
    new_start: usize,
    lines: &[DiffLine],
) -> Vec<(Option<usize>, Option<usize>)> {
    let (mut old, mut new) = (old_start, new_start);
    lines
        .iter()
        .map(|line| {
            let pair = match line {
                DiffLine::Context(_) => (Some(old), Some(new)),
                DiffLine::Addition(_) => (None, Some(new)),
                DiffLine::Deletion(_) => (Some(old), None),
                DiffLine::NoNewline => (None, None),
            };
            old += usize::from(pair.0.is_some());
            new += usize::from(pair.1.is_some());
            pair
        })
        .collect()
}

fn is_change(pair: &(Option<usize>, Option<usize>)) -> bool {
    pair.0.is_some() != pair.1.is_some()
}

/// The hunk of `current` that is `displayed`: the same lines, at the same place
/// in at least one of the two files. Staging or discarding another hunk, or an
/// edit elsewhere in the file, moves a hunk in one of them and leaves it alone
/// in the other. `None` when it is gone, changed, or could be either of two.
fn find_hunk<'a>(displayed: &DiffHunk, current: &'a [CurrentHunk]) -> Option<&'a CurrentHunk> {
    let same_old = |hunk: &CurrentHunk| hunk.old_start == displayed.old_start as usize;
    let same_new = |hunk: &CurrentHunk| hunk.new_start == displayed.new_start as usize;
    let candidates: Vec<&CurrentHunk> = current
        .iter()
        .filter(|hunk| (same_old(hunk) || same_new(hunk)) && hunk.shown == displayed.lines)
        .collect();
    match candidates.as_slice() {
        [only] => Some(only),
        several => several
            .iter()
            .copied()
            .find(|hunk| same_old(hunk) && same_new(hunk)),
    }
}

/// The selected lines, numbered as in the diff as it is now.
struct Located {
    lines: SelectedLines,
    /// Every change in the file is selected.
    everything: bool,
}

fn locate(change: &PartialChange, current: &[CurrentHunk]) -> Result<Located> {
    let stale = || {
        error(msg!(
            "git.partial.stale",
            path = change.displayed.path.display()
        ))
    };
    let wanted_lines = match &change.selection {
        DiffSelection::Hunks(_) => None,
        DiffSelection::Lines(lines) => Some(SelectedLines::from_pairs(lines)),
    };
    if let DiffSelection::Hunks(hunks) = &change.selection {
        if hunks
            .iter()
            .any(|&index| index >= change.displayed.hunks.len())
        {
            return Err(stale());
        }
    }

    let mut picked = Vec::new();
    for (index, hunk) in change.displayed.hunks.iter().enumerate() {
        let shown = line_numbers(
            hunk.old_start as usize,
            hunk.new_start as usize,
            &hunk.lines,
        );
        let selected: Vec<usize> = shown
            .iter()
            .enumerate()
            .filter(|(_, pair)| {
                is_change(pair)
                    && match (&change.selection, &wanted_lines) {
                        (DiffSelection::Hunks(hunks), _) => hunks.contains(&index),
                        (_, Some(wanted)) => wanted.contains_pair(pair),
                        (_, None) => false,
                    }
            })
            .map(|(position, _)| position)
            .collect();
        if selected.is_empty() {
            continue;
        }
        let now = find_hunk(hunk, current).ok_or_else(stale)?;
        let numbers = line_numbers(now.old_start, now.new_start, &now.shown);
        picked.extend(selected.into_iter().map(|position| numbers[position]));
    }
    if picked.is_empty() {
        return Err(stale());
    }

    let changes: usize = current
        .iter()
        .flat_map(|hunk| &hunk.shown)
        .filter(|line| matches!(line, DiffLine::Addition(_) | DiffLine::Deletion(_)))
        .count();
    Ok(Located {
        everything: picked.len() == changes,
        lines: SelectedLines::from_pairs(&picked),
    })
}

// ── Rebuilding the changed side ───────────────────────────────────────────────

/// `base` with the `selected` changes of `hunks` made or taken back, or all of
/// them.
fn rebuild(
    base: &[u8],
    hunks: &[Vec<ScopedLine>],
    direction: WorktreePatchDirection,
    selected: Option<&SelectedLines>,
) -> Vec<u8> {
    rewrite_side(
        &split_keeping_terminators(base),
        hunks,
        direction,
        None,
        selected,
    )
}

/// Whether what git stores for `path` goes through something libgit2 leaves
/// out: a clean filter that is a program, such as Git LFS, or a working-tree
/// encoding. libgit2 then diffs the file's own bytes, which are not the ones
/// git would put in the index.
fn has_external_filter(repo: &Repository, path: &Path) -> Result<bool> {
    let attribute = |name| repo.get_attr(path, name, AttrCheckFlags::FILE_THEN_INDEX);
    if attribute("working-tree-encoding")?.is_some() {
        return Ok(true);
    }
    let Some(filter) = attribute("filter")? else {
        return Ok(false);
    };
    let config = repo.config()?.snapshot()?;
    Ok(["clean", "process"].iter().any(|program| {
        config
            .get_str(&format!("filter.{filter}.{program}"))
            .is_ok_and(|command| !command.is_empty())
    }))
}

fn whole_only(path: &Path) -> anyhow::Error {
    error(msg!("git.partial.whole_only", path = path.display()))
}

fn filtered(path: &Path) -> anyhow::Error {
    error(msg!("git.partial.filtered", path = path.display()))
}

fn is_regular_mode(mode: u32) -> bool {
    matches!(mode & 0o170000, 0o100000)
}

/// The mode a new index entry for the file described by `metadata` gets.
fn mode_on_disk(repo: &Repository, metadata: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let honoured = repo
            .config()
            .and_then(|config| config.get_bool("core.filemode"))
            .unwrap_or(true);
        if honoured && metadata.permissions().mode() & 0o100 != 0 {
            return FileMode::BlobExecutable.into();
        }
    }
    #[cfg(not(unix))]
    let _ = (repo, metadata);
    FileMode::Blob.into()
}

/// `path` as the index spells it.
fn index_path(path: &Path) -> Vec<u8> {
    let bytes = path.as_os_str().as_encoded_bytes().to_vec();
    #[cfg(windows)]
    let bytes = bytes
        .into_iter()
        .map(|byte| if byte == b'\\' { b'/' } else { byte })
        .collect();
    bytes
}

/// An index entry with no record of a file on disk, so git compares content
/// the next time it looks.
fn bare_entry(path: &Path, mode: u32, id: Oid) -> IndexEntry {
    IndexEntry {
        ctime: IndexTime::new(0, 0),
        mtime: IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        file_size: 0,
        id,
        flags: 0,
        flags_extended: 0,
        path: index_path(path),
    }
}

/// Hold `content` for `path` in `index`: `entry` with its mode and flags kept,
/// or a new entry with `new_mode`.
fn put_content(
    index: &mut Index,
    path: &Path,
    entry: Option<IndexEntry>,
    new_mode: u32,
    content: &[u8],
) -> Result<()> {
    let mut updated = bare_entry(path, new_mode, Oid::ZERO_SHA1);
    if let Some(entry) = entry {
        updated.mode = entry.mode;
        updated.flags = entry.flags;
        updated.flags_extended =
            entry.flags_extended & !IndexEntryExtendedFlag::INTENT_TO_ADD.bits();
        updated.path = entry.path;
    }
    index.add_frombuffer(&updated, content)?;
    Ok(())
}

/// Stage, unstage or discard what `change` selects, in the checkout at
/// `worktree_path`. Returns what a discard rewrote on disk, for undo.
pub fn apply_partial_change(
    worktree_path: &Path,
    change: &PartialChange,
) -> Result<Vec<WorktreeFileSnapshot>> {
    let path = change.displayed.path.as_path();
    validate_relative_file_path(path)?;
    if change.options.ignores_whitespace() {
        return Err(error(msg!("diff.ignore_whitespace.blocked")));
    }

    let repo = Repository::open(worktree_path).with_context(|| {
        format!(
            "Failed to open the repository at {}",
            worktree_path.display()
        )
    })?;
    let _mutation_guard = WORKTREE_MUTATION_LOCK.lock();
    let mut index = repo.index()?;
    if (1..=3).any(|stage| index.get_path(path, stage).is_some()) {
        return Err(error(msg!("git.partial.conflicted", path = path.display())));
    }

    let staged = change.action == PartialAction::Unstage;
    let current = current_hunks(&diff_of_file(&repo, path, staged, change.options)?, path)?;
    let located = locate(change, &current)?;
    let hunks: Vec<Vec<ScopedLine>> = current.into_iter().map(|hunk| hunk.lines).collect();

    match change.action {
        PartialAction::Stage => stage(&repo, &mut index, path, &hunks, &located)?,
        PartialAction::Unstage => unstage(&repo, &mut index, path, &hunks, &located)?,
        PartialAction::Discard => {
            return discard(&repo, &index, path, &hunks, &located).map(|snapshot| vec![snapshot]);
        }
    }
    index.write()?;
    Ok(Vec::new())
}

fn workdir(repo: &Repository) -> Result<&Path> {
    repo.workdir()
        .context("This is a bare repository, so it has no working tree.")
}

fn blob_content(repo: &Repository, id: Option<Oid>) -> Result<Vec<u8>> {
    Ok(match id {
        Some(id) => repo.find_blob(id)?.content().to_vec(),
        None => Vec::new(),
    })
}

fn stage(
    repo: &Repository,
    index: &mut Index,
    path: &Path,
    hunks: &[Vec<ScopedLine>],
    located: &Located,
) -> Result<()> {
    let absolute = workdir(repo)?.join(path);
    let on_disk = match std::fs::symlink_metadata(&absolute) {
        Ok(metadata) => Some(metadata),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            None
        }
        Err(error) => return Err(error.into()),
    };
    let entry = index.get_path(path, 0);
    let Some(metadata) = on_disk else {
        // Every line gone from a file that is gone too is its deletion.
        if located.everything {
            index.remove_path(path)?;
            return Ok(());
        }
        let entry = entry.filter(|entry| is_regular_mode(entry.mode));
        let entry = entry.ok_or_else(|| whole_only(path))?;
        let base = blob_content(repo, Some(entry.id))?;
        let content = rebuild(
            &base,
            hunks,
            WorktreePatchDirection::Apply,
            Some(&located.lines),
        );
        let mode = entry.mode;
        return put_content(index, path, Some(entry), mode, &content);
    };

    let text_on_both_sides = metadata.is_file()
        && entry
            .as_ref()
            .is_none_or(|entry| is_regular_mode(entry.mode));
    if !text_on_both_sides {
        if !located.everything {
            return Err(whole_only(path));
        }
        index.add_path(path)?;
        return Ok(());
    }

    let base = blob_content(repo, entry.as_ref().map(|entry| entry.id))?;
    let mut content = rebuild(
        &base,
        hunks,
        WorktreePatchDirection::Apply,
        Some(&located.lines),
    );
    if has_external_filter(repo, path)? {
        let on_disk = std::fs::read(&absolute)
            .with_context(|| format!("Failed to read {}", absolute.display()))?;
        let stored = clean_worktree_bytes(workdir(repo)?, path, &on_disk)?;
        if located.everything {
            content = stored;
        } else if stored != rebuild(&base, hunks, WorktreePatchDirection::Apply, None) {
            return Err(filtered(path));
        }
    }
    put_content(index, path, entry, mode_on_disk(repo, &metadata), &content)
}

fn unstage(
    repo: &Repository,
    index: &mut Index,
    path: &Path,
    hunks: &[Vec<ScopedLine>],
    located: &Located,
) -> Result<()> {
    let committed = match head_tree(repo)? {
        Some(tree) => match tree.get_path(path) {
            // A folder there is not this file: the file took its place.
            Ok(entry) => (entry.kind() != Some(git2::ObjectType::Tree))
                .then(|| (entry.id(), entry.filemode() as u32)),
            Err(error) if error.code() == git2::ErrorCode::NotFound => None,
            Err(error) => return Err(error.into()),
        },
        None => None,
    };
    let entry = index.get_path(path, 0);
    let text_on_both_sides = committed.is_none_or(|(_, mode)| is_regular_mode(mode))
        && entry
            .as_ref()
            .is_none_or(|entry| is_regular_mode(entry.mode));

    if located.everything {
        match (committed, entry) {
            (None, _) => index.remove_path(path)?,
            (Some((id, mode)), entry) => {
                let mut restored = bare_entry(path, mode, id);
                if let Some(entry) = entry.filter(|_| text_on_both_sides) {
                    // A staged mode change is not among the lines unstaged.
                    restored.mode = entry.mode;
                    restored.flags = entry.flags;
                    restored.flags_extended = entry.flags_extended;
                }
                index.add(&restored)?;
            }
        }
        return Ok(());
    }
    if !text_on_both_sides {
        return Err(whole_only(path));
    }
    let base = blob_content(repo, entry.as_ref().map(|entry| entry.id))?;
    let content = rebuild(
        &base,
        hunks,
        WorktreePatchDirection::Revert,
        Some(&located.lines),
    );
    let mode = committed.map_or(FileMode::Blob.into(), |(_, mode)| mode);
    put_content(index, path, entry, mode, &content)
}

/// Whether `on_disk` is `stored` with only its line endings converted.
fn differs_only_in_line_endings(on_disk: &[u8], stored: &[u8]) -> bool {
    fn text(line: &[u8]) -> (&[u8], bool) {
        match line.strip_suffix(b"\n") {
            Some(text) => (text.strip_suffix(b"\r").unwrap_or(text), true),
            None => (line, false),
        }
    }
    let (on_disk, stored) = (
        split_keeping_terminators(on_disk),
        split_keeping_terminators(stored),
    );
    on_disk.len() == stored.len()
        && on_disk
            .iter()
            .zip(&stored)
            .all(|(on_disk, stored)| text(on_disk) == text(stored))
}

/// `hunks` with the lines they bring back ended with `\r\n`.
fn with_crlf(hunks: &[Vec<ScopedLine>]) -> Vec<Vec<ScopedLine>> {
    let mut hunks = hunks.to_vec();
    for line in hunks.iter_mut().flatten() {
        if let ScopedLine::Deletion { text, .. } = line {
            if text.ends_with(b"\n") && !text.ends_with(b"\r\n") {
                text.pop();
                text.extend_from_slice(b"\r\n");
            }
        }
    }
    hunks
}

fn discard(
    repo: &Repository,
    index: &Index,
    path: &Path,
    hunks: &[Vec<ScopedLine>],
    located: &Located,
) -> Result<WorktreeFileSnapshot> {
    let entry = index
        .get_path(path, 0)
        .ok_or_else(|| error(msg!("git.partial.untracked", path = path.display())))?;
    if !is_regular_mode(entry.mode) {
        return Err(whole_only(path));
    }
    let workdir = workdir(repo)?
        .canonicalize()
        .context("Failed to resolve the working-tree root")?;
    if std::fs::symlink_metadata(workdir.join(path)).is_ok_and(|metadata| !metadata.is_file()) {
        return Err(whole_only(path));
    }

    let revert = |base: &[u8], hunks: &[Vec<ScopedLine>]| {
        rebuild(
            base,
            hunks,
            WorktreePatchDirection::Revert,
            Some(&located.lines),
        )
    };
    let before = read_worktree_file_state(&workdir, path)?;
    let after = match &before {
        None => {
            let content = revert(&[], hunks);
            let mode = if entry.mode & 0o100 != 0 {
                FileMode::BlobExecutable
            } else {
                FileMode::Blob
            };
            WorktreeFileState {
                contents: smudge_canonical_bytes(&workdir, path, &content)?,
                permissions: permissions_for_new_file(mode),
            }
        }
        Some(state) => {
            // The diff's new side: what is on disk, as it would be stored.
            let index_content = blob_content(repo, Some(entry.id))?;
            let stored = rebuild(&index_content, hunks, WorktreePatchDirection::Apply, None);
            let contents = if has_external_filter(repo, path)? {
                if clean_worktree_bytes(&workdir, path, &state.contents)? != stored {
                    return Err(filtered(path));
                }
                smudge_canonical_bytes(&workdir, path, &revert(&stored, hunks))?
            } else if state.contents == stored {
                revert(&state.contents, hunks)
            } else if differs_only_in_line_endings(&state.contents, &stored) {
                // Kept lines keep the endings they have on disk.
                if split_keeping_terminators(&state.contents)[0].ends_with(b"\r\n") {
                    revert(&state.contents, &with_crlf(hunks))
                } else {
                    revert(&state.contents, hunks)
                }
            } else if clean_worktree_bytes(&workdir, path, &state.contents)? == stored {
                // Another conversion libgit2 makes, such as `$Id$`.
                smudge_canonical_bytes(&workdir, path, &revert(&stored, hunks))?
            } else {
                return Err(error(msg!("git.partial.stale", path = path.display())));
            };
            WorktreeFileState {
                contents,
                permissions: state.permissions.clone(),
            }
        }
    };
    let after = Some(after);
    replace_file_if_unchanged(&workdir, path, &before, &after, "discard changes in")?;
    Ok(WorktreeFileSnapshot {
        path: path.to_path_buf(),
        before,
        expected_after: after,
    })
}

// ── GitProject operation ──────────────────────────────────────────────────────

impl GitProject {
    /// Stage, unstage or discard the part of a file's diff `change` selects, in
    /// the checkout at `worktree_path`. A discard also emits
    /// [`GitProjectEvent::WorktreePatchApplied`] with what it overwrote.
    pub fn apply_partial_change_at(
        &mut self,
        change: PartialChange,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let worktree_path = worktree_path.to_path_buf();
        let task_worktree_path = worktree_path.clone();
        let repo_path = self.repo_path.clone();
        let refresh = self.operation_refresh(&worktree_path);
        let branch_name = self.head_branch.clone();
        let kind = change.kind();
        let Phrases {
            running,
            done,
            failed,
        } = change.phrases();
        let operation_id = self.begin_operation(kind, running, None, branch_name.clone(), cx);

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result: Result<(Vec<WorktreeFileSnapshot>, Result<RefreshData>)> = cx
                .background_executor()
                .spawn(async move {
                    run_mutation_then_refresh(
                        || apply_partial_change(&task_worktree_path, &change),
                        || refresh.gather(),
                    )
                })
                .await;

            cx.update(|cx| {
                this.update(cx, |this, cx| {
                    let (snapshots, refreshed) = match result {
                        Ok(applied) => applied,
                        Err(e) => {
                            this.fail_op(
                                operation_id,
                                kind,
                                failed,
                                error_message(&e),
                                (None, branch_name, false),
                                cx,
                            );
                            cx.notify();
                            return Err(e);
                        }
                    };
                    let mut summary = done;
                    let undoable = snapshots_fit_undo_stack(&snapshots);
                    if !undoable {
                        summary = msg!(
                            "git.patch.with_note",
                            summary = summary,
                            note = msg!("git.patch.note.no_undo")
                        );
                    }
                    let refresh_succeeded = match refreshed {
                        Ok(data) => {
                            this.apply_operation_refresh(data, cx);
                            true
                        }
                        Err(error) => {
                            log::warn!("{kind:?} succeeded but status refresh failed: {error:#}");
                            summary = msg!(
                                "git.patch.with_note",
                                summary = summary,
                                note = msg!("git.patch.note.refresh_failed")
                            );
                            false
                        }
                    };
                    this.complete_op(
                        operation_id,
                        kind,
                        summary.clone(),
                        (None, None, branch_name),
                        cx,
                    );
                    if undoable && !snapshots.is_empty() {
                        cx.emit(GitProjectEvent::WorktreePatchApplied {
                            label: summary,
                            snapshots,
                            repo_path,
                            worktree_path,
                        });
                    }
                    if refresh_succeeded {
                        cx.emit(GitProjectEvent::StatusChanged);
                    }
                    cx.notify();
                    Ok(())
                })
            })?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{compute_file_diff, restore_worktree_files};
    use crate::types::FileChangeKind;
    use rgitui_settings::{ContextLines, DiffAlgorithm, IgnoreWhitespace};
    use rgitui_test_support::TempRepo;

    use PartialAction::{Discard, Stage, Unstage};

    const FILE: &str = "file.txt";

    fn displayed(fixture: &TempRepo, path: &str, action: PartialAction) -> Arc<FileDiff> {
        displayed_under(fixture, path, action, DiffContentOptions::default())
    }

    fn displayed_under(
        fixture: &TempRepo,
        path: &str,
        action: PartialAction,
        options: DiffContentOptions,
    ) -> Arc<FileDiff> {
        let staged = action == Unstage;
        Arc::new(compute_file_diff(fixture.path(), Path::new(path), staged, options).unwrap())
    }

    fn change(
        action: PartialAction,
        displayed: &Arc<FileDiff>,
        selection: DiffSelection,
    ) -> PartialChange {
        PartialChange {
            action,
            displayed: Arc::clone(displayed),
            options: DiffContentOptions::default(),
            selection,
        }
    }

    fn hunks(indices: &[usize]) -> DiffSelection {
        DiffSelection::Hunks(indices.to_vec())
    }

    /// Run `action` on `selection` of the diff as it is right now.
    fn run(
        fixture: &TempRepo,
        path: &str,
        action: PartialAction,
        selection: DiffSelection,
    ) -> Result<Vec<WorktreeFileSnapshot>> {
        let diff = displayed(fixture, path, action);
        apply_partial_change(fixture.path(), &change(action, &diff, selection))
    }

    /// What the index on disk holds for `path`: its mode and content.
    fn staged(fixture: &TempRepo, path: &str) -> Option<(u32, Vec<u8>)> {
        let repo = Repository::open(fixture.path()).unwrap();
        let entry = repo.index().unwrap().get_path(Path::new(path), 0)?;
        let content = blob_content(&repo, Some(entry.id)).unwrap();
        Some((entry.mode, content))
    }

    fn staged_text(fixture: &TempRepo, path: &str) -> Option<String> {
        staged(fixture, path).map(|(_, content)| String::from_utf8(content).unwrap())
    }

    fn on_disk(fixture: &TempRepo, path: &str) -> Vec<u8> {
        std::fs::read(fixture.path().join(path)).unwrap()
    }

    fn assert_stale(error: anyhow::Error) {
        assert!(
            error.to_string().contains("changed after the diff"),
            "{error:#}"
        );
    }

    fn set_config(fixture: &TempRepo, key: &str, value: &str) {
        fixture
            .repo()
            .config()
            .unwrap()
            .set_str(key, value)
            .unwrap();
    }

    /// The changed lines of `diff` in order, as the viewer numbers them.
    fn all_changes(diff: &FileDiff) -> Vec<(Option<usize>, Option<usize>)> {
        diff.hunks
            .iter()
            .flat_map(|hunk| {
                line_numbers(
                    hunk.old_start as usize,
                    hunk.new_start as usize,
                    &hunk.lines,
                )
            })
            .filter(is_change)
            .collect()
    }

    /// Thirty numbered lines with `changed` of them marked.
    fn numbered(changed: &[usize]) -> String {
        (1..=30)
            .map(|line| {
                if changed.contains(&line) {
                    format!("line {line} changed\n")
                } else {
                    format!("line {line}\n")
                }
            })
            .collect()
    }

    // ── Which hunk ────────────────────────────────────────────────

    #[test]
    fn staging_the_next_displayed_hunk_before_a_refresh_stages_that_hunk() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, &numbered(&[]), "base");
        fixture.write_file(FILE, &numbered(&[2, 15, 28]));
        let diff = displayed(&fixture, FILE, Stage);
        assert_eq!(diff.hunks.len(), 3);

        for hunk in [0, 1] {
            apply_partial_change(fixture.path(), &change(Stage, &diff, hunks(&[hunk]))).unwrap();
        }

        assert_eq!(staged_text(&fixture, FILE).unwrap(), numbered(&[2, 15]));
    }

    #[test]
    fn unstaging_and_discarding_from_a_diff_behind_the_file_hit_the_displayed_hunks() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, &numbered(&[]), "base");
        fixture.write_file(FILE, &numbered(&[2, 15, 28]));
        fixture.stage(FILE);
        let diff = displayed(&fixture, FILE, Unstage);
        for hunk in [0, 1] {
            apply_partial_change(fixture.path(), &change(Unstage, &diff, hunks(&[hunk]))).unwrap();
        }
        assert_eq!(staged_text(&fixture, FILE).unwrap(), numbered(&[28]));

        let diff = displayed(&fixture, FILE, Discard);
        assert_eq!(diff.hunks.len(), 2);
        for hunk in [0, 1] {
            apply_partial_change(fixture.path(), &change(Discard, &diff, hunks(&[hunk]))).unwrap();
        }
        assert_eq!(on_disk(&fixture, FILE), numbered(&[28]).into_bytes());
    }

    #[test]
    fn a_hunk_edited_since_it_was_drawn_is_refused() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, &numbered(&[]), "base");
        fixture.write_file(FILE, &numbered(&[2, 15]));
        let diff = displayed(&fixture, FILE, Stage);
        let edited = numbered(&[2, 15]).replace("line 15 changed", "line 15 changed again");
        fixture.write_file(FILE, &edited);

        for action in [Stage, Discard] {
            for selection in [hunks(&[1]), DiffSelection::Lines(vec![(None, Some(15))])] {
                assert_stale(
                    apply_partial_change(fixture.path(), &change(action, &diff, selection))
                        .unwrap_err(),
                );
            }
        }
        assert_eq!(staged_text(&fixture, FILE).unwrap(), numbered(&[]));
        assert_eq!(on_disk(&fixture, FILE), edited.into_bytes());
    }

    #[test]
    fn a_hunk_already_staged_is_refused() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, &numbered(&[]), "base");
        fixture.write_file(FILE, &numbered(&[2, 15, 28]));
        let request = change(Stage, &displayed(&fixture, FILE, Stage), hunks(&[1]));
        apply_partial_change(fixture.path(), &request).unwrap();
        assert_stale(apply_partial_change(fixture.path(), &request).unwrap_err());
        assert_eq!(staged_text(&fixture, FILE).unwrap(), numbered(&[15]));
    }

    #[test]
    fn a_hunk_that_an_edit_above_it_moved_is_still_the_one_staged() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, &numbered(&[]), "base");
        fixture.write_file(FILE, &numbered(&[15]));
        let diff = displayed(&fixture, FILE, Stage);
        fixture.write_file(FILE, &format!("new\nlines\n{}", numbered(&[15])));

        apply_partial_change(fixture.path(), &change(Stage, &diff, hunks(&[0]))).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), numbered(&[15]));
    }

    #[test]
    fn a_hunk_repeated_in_the_file_is_told_apart_by_its_place() {
        // Both changes and everything around them read the same.
        let block = "x\na\nb\nc\nold\nc\nb\na\nx\n";
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, &block.repeat(2), "base");
        fixture.write_file(FILE, &block.replace("old", "new").repeat(2));
        run(&fixture, FILE, Stage, hunks(&[1])).unwrap();
        assert_eq!(
            staged_text(&fixture, FILE).unwrap(),
            format!("{block}{}", block.replace("old", "new"))
        );
    }

    #[test]
    fn several_hunks_are_staged_unstaged_and_discarded_in_one_request() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, &numbered(&[]), "base");
        fixture.write_file(FILE, &numbered(&[2, 15, 28]));

        run(&fixture, FILE, Stage, hunks(&[0, 2])).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), numbered(&[2, 28]));

        fixture.stage(FILE);
        run(&fixture, FILE, Unstage, hunks(&[0, 2])).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), numbered(&[15]));

        run(&fixture, FILE, Discard, hunks(&[0, 1])).unwrap();
        assert_eq!(on_disk(&fixture, FILE), numbered(&[15]).into_bytes());
    }

    // ── Which lines ───────────────────────────────────────────────

    /// The bytes the side being changed should hold once the `selected` of
    /// `pairs` changed: each base line stays unless it is selected, and its
    /// counterpart joins it when that is selected.
    fn expected(
        pairs: &[(&str, &str)],
        selected: &[(Option<usize>, Option<usize>)],
        revert: bool,
    ) -> String {
        let mut out = String::from("first\n");
        for (index, (old, new)) in pairs.iter().enumerate() {
            // The block starts at line 2 on both sides.
            let old_selected = selected.contains(&(Some(index + 2), None));
            let new_selected = selected.contains(&(None, Some(index + 2)));
            let (keep_old, keep_new) = if revert {
                (old_selected, !new_selected)
            } else {
                (!old_selected, new_selected)
            };
            for (keep, line) in [(keep_old, old), (keep_new, new)] {
                if keep {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        out.push_str("last\n");
        out
    }

    #[test]
    fn every_subset_of_a_replaced_block_gives_the_expected_bytes() {
        let pairs = [("two", "TWO"), ("three", "THREE"), ("four", "FOUR")];
        let before = "first\ntwo\nthree\nfour\nlast\n";
        let after = "first\nTWO\nTHREE\nFOUR\nlast\n";
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, before, "base");

        for subset in 1_u32..64 {
            for action in [Stage, Unstage, Discard] {
                fixture.write_file(FILE, if action == Discard { before } else { after });
                if action == Stage {
                    fixture.write_file(FILE, before);
                }
                fixture.stage(FILE);
                fixture.write_file(FILE, after);
                let diff = displayed(&fixture, FILE, action);
                let changes = all_changes(&diff);
                assert_eq!(changes.len(), 6);
                let selected: Vec<_> = changes
                    .into_iter()
                    .enumerate()
                    .filter(|(bit, _)| subset & (1 << bit) != 0)
                    .map(|(_, pair)| pair)
                    .collect();

                let request = change(action, &diff, DiffSelection::Lines(selected.clone()));
                apply_partial_change(fixture.path(), &request).unwrap();
                let result = if action == Discard {
                    assert_eq!(staged_text(&fixture, FILE).unwrap(), before);
                    String::from_utf8(on_disk(&fixture, FILE)).unwrap()
                } else {
                    assert_eq!(on_disk(&fixture, FILE), after.as_bytes());
                    staged_text(&fixture, FILE).unwrap()
                };
                assert_eq!(
                    result,
                    expected(&pairs, &selected, action != Stage),
                    "{action:?} of {selected:?}"
                );
            }
        }
    }

    #[test]
    fn one_of_two_deleted_lines_can_be_staged_and_unstaged() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, "a\nb\nc\nd\n", "base");
        fixture.write_file(FILE, "a\nd\n");
        let line_c = || DiffSelection::Lines(vec![(Some(3), None)]);
        run(&fixture, FILE, Stage, line_c()).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "a\nb\nd\n");

        fixture.stage(FILE);
        run(&fixture, FILE, Unstage, line_c()).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "a\nc\nd\n");
    }

    #[test]
    fn lines_after_an_unterminated_last_line_can_be_staged_alone() {
        let fixture = TempRepo::init();
        for (selected, result) in [
            (vec![4], "a\nb\nd\n"),
            (vec![3], "a\nb\nc\n"),
            (vec![3, 4], "a\nb\nc\nd\n"),
        ] {
            fixture.commit_file(FILE, "a\nb", "base");
            fixture.write_file(FILE, "a\nb\nc\nd\n");
            let lines = selected.iter().map(|line| (None, Some(*line))).collect();
            run(&fixture, FILE, Stage, DiffSelection::Lines(lines)).unwrap();
            assert_eq!(staged_text(&fixture, FILE).unwrap(), result);
        }
    }

    #[test]
    fn a_missing_final_newline_survives_staging_unstaging_and_discarding() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, "a\nb", "base");
        fixture.write_file(FILE, "a\nB");
        run(&fixture, FILE, Stage, hunks(&[0])).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "a\nB");
        run(&fixture, FILE, Unstage, hunks(&[0])).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "a\nb");
        run(&fixture, FILE, Discard, hunks(&[0])).unwrap();
        assert_eq!(on_disk(&fixture, FILE), b"a\nb");
    }

    #[test]
    fn selecting_only_unchanged_lines_is_refused() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, "a\nb\n", "base");
        fixture.write_file(FILE, "a\nB\n");
        let context = DiffSelection::Lines(vec![(Some(1), Some(1))]);
        assert!(run(&fixture, FILE, Stage, context).is_err());
    }

    // ── Bytes ─────────────────────────────────────────────────────

    #[test]
    fn text_that_is_not_utf8_is_staged_and_unstaged_byte_for_byte() {
        let fixture = TempRepo::init();
        fixture.write_file_bytes(FILE, b"caf\xe9\nplain\nlast\n");
        fixture.stage(FILE);
        fixture.commit("latin-1");
        // The context, the deleted and the added line all hold latin-1.
        fixture.write_file_bytes(FILE, b"caf\xe9\nd\xe9j\xe0 vu\nlast\n\xe9t\xe9\n");

        run(&fixture, FILE, Stage, hunks(&[0])).unwrap();
        assert_eq!(
            staged(&fixture, FILE).unwrap().1,
            b"caf\xe9\nd\xe9j\xe0 vu\nlast\n\xe9t\xe9\n"
        );
        let first = DiffSelection::Lines(vec![(Some(2), None), (None, Some(2))]);
        run(&fixture, FILE, Unstage, first).unwrap();
        assert_eq!(
            staged(&fixture, FILE).unwrap().1,
            b"caf\xe9\nplain\nlast\n\xe9t\xe9\n"
        );
        run(&fixture, FILE, Discard, hunks(&[0])).unwrap();
        assert_eq!(
            on_disk(&fixture, FILE),
            b"caf\xe9\nplain\nlast\n\xe9t\xe9\n"
        );
    }

    #[test]
    fn a_very_long_changed_line_is_staged_whole() {
        let long: String = (0..2 * 1024 * 1024)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        for selection in [
            hunks(&[0]),
            DiffSelection::Lines(vec![(Some(1), None), (None, Some(1))]),
        ] {
            let fixture = TempRepo::init();
            fixture.commit_file("bundle.js", "short\n", "init");
            fixture.write_file("bundle.js", &format!("{long}\n"));
            run(&fixture, "bundle.js", Stage, selection).unwrap();
            assert_eq!(
                staged_text(&fixture, "bundle.js").unwrap(),
                format!("{long}\n")
            );
        }
    }

    #[test]
    fn converted_line_endings_stay_as_they_are_on_each_side() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, "a\nb\nc\nd\n", "base");
        set_config(&fixture, "core.autocrlf", "true");
        fixture.write_file(FILE, "a\r\nB\r\nc\r\nD\r\n");

        let second = |old, new| DiffSelection::Lines(vec![(Some(old), None), (None, Some(new))]);
        run(&fixture, FILE, Stage, second(2, 2)).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "a\nB\nc\nd\n");

        run(&fixture, FILE, Discard, second(4, 4)).unwrap();
        assert_eq!(on_disk(&fixture, FILE), b"a\r\nB\r\nc\r\nd\r\n");
    }

    #[test]
    fn a_file_with_crlf_in_the_repository_keeps_it() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, "a\r\nb", "base");
        fixture.write_file(FILE, "a\r\nb\r\nc\r\n");
        // `b` stays unterminated in the index until a line follows it.
        run(
            &fixture,
            FILE,
            Stage,
            DiffSelection::Lines(vec![(None, Some(3))]),
        )
        .unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "a\r\nb\r\nc\r\n");
    }

    #[test]
    fn a_file_behind_a_filter_program_is_only_taken_whole() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, "stored a\nstored b\n", "base");
        // Stores `stored` for `local`.
        set_config(&fixture, "filter.swap.clean", "sed s/local/stored/");
        set_config(&fixture, "filter.swap.smudge", "sed s/stored/local/");
        fixture.write_file(".gitattributes", "*.txt filter=swap\n");
        fixture.write_file(FILE, "local a\nlocal B\n");

        let line = DiffSelection::Lines(vec![(None, Some(2))]);
        for action in [Stage, Discard] {
            let error = run(&fixture, FILE, action, line.clone()).unwrap_err();
            assert!(error.to_string().contains("Git filter"), "{error:#}");
        }
        run(&fixture, FILE, Stage, hunks(&[0])).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "stored a\nstored B\n");
    }

    // ── New, deleted and special files ────────────────────────────

    #[test]
    fn an_untracked_file_is_staged_whole_or_in_part_and_unstaged_to_untracked() {
        let fixture = TempRepo::init();
        fixture.commit_file("other.txt", "x\n", "base");
        fixture.write_file("dir/new.txt", "a\nb\nc\n");
        let path = "dir/new.txt";

        let lines = DiffSelection::Lines(vec![(None, Some(1)), (None, Some(3))]);
        run(&fixture, path, Stage, lines).unwrap();
        assert_eq!(
            staged(&fixture, path).unwrap(),
            (0o100644, b"a\nc\n".to_vec())
        );
        run(&fixture, path, Stage, hunks(&[0])).unwrap();
        assert_eq!(staged_text(&fixture, path).unwrap(), "a\nb\nc\n");

        let line = DiffSelection::Lines(vec![(None, Some(2))]);
        run(&fixture, path, Unstage, line).unwrap();
        assert_eq!(staged_text(&fixture, path).unwrap(), "a\nc\n");
        run(&fixture, path, Unstage, hunks(&[0])).unwrap();
        assert_eq!(staged(&fixture, path), None);
        assert_eq!(on_disk(&fixture, path), b"a\nb\nc\n");
    }

    #[test]
    fn an_untracked_file_has_nothing_to_discard_a_hunk_to() {
        let fixture = TempRepo::init();
        fixture.write_file(FILE, "a\n");
        assert!(run(&fixture, FILE, Discard, hunks(&[0])).is_err());
        assert_eq!(on_disk(&fixture, FILE), b"a\n");
    }

    #[test]
    fn a_deleted_file_is_staged_as_deleted_or_shortened_and_restored() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, "a\nb\nc\n", "base");
        std::fs::remove_file(fixture.path().join(FILE)).unwrap();

        let line = DiffSelection::Lines(vec![(Some(2), None)]);
        run(&fixture, FILE, Stage, line.clone()).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "a\nc\n");
        run(&fixture, FILE, Stage, hunks(&[0])).unwrap();
        assert_eq!(staged(&fixture, FILE), None);

        run(&fixture, FILE, Unstage, line).unwrap();
        assert_eq!(staged(&fixture, FILE).unwrap(), (0o100644, b"b\n".to_vec()));
        fixture.repo().index().unwrap().read(true).unwrap();
        run(&fixture, FILE, Unstage, hunks(&[0])).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "a\nb\nc\n");

        let snapshots = run(&fixture, FILE, Discard, hunks(&[0])).unwrap();
        assert_eq!(on_disk(&fixture, FILE), b"a\nb\nc\n");
        assert_eq!(snapshots[0].before, None);
    }

    #[test]
    fn unstaging_a_whole_deletion_brings_the_entry_back() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, "a\nb\n", "base");
        let mut index = fixture.repo().index().unwrap();
        index.remove_path(Path::new(FILE)).unwrap();
        index.write().unwrap();
        run(&fixture, FILE, Unstage, hunks(&[0])).unwrap();
        assert_eq!(
            staged(&fixture, FILE).unwrap(),
            (0o100644, b"a\nb\n".to_vec())
        );
        assert_eq!(displayed(&fixture, FILE, Stage).hunks.len(), 0);
    }

    #[test]
    fn a_file_that_replaced_a_folder_is_unstaged_from_its_diff() {
        let fixture = TempRepo::init();
        fixture.commit_file("a/one.txt", "one\n", "base");
        std::fs::remove_dir_all(fixture.path().join("a")).unwrap();
        fixture.write_file("a", "file\n");
        let mut index = fixture.repo().index().unwrap();
        index.remove_path(Path::new("a/one.txt")).unwrap();
        index.write().unwrap();
        fixture.stage("a");

        let diff = displayed(&fixture, "a", Unstage);
        assert_eq!(diff.kind, crate::FileChangeKind::Added);
        assert_eq!((diff.additions, diff.deletions), (1, 0));
        run(&fixture, "a", Unstage, hunks(&[0])).unwrap();

        assert_eq!(staged(&fixture, "a"), None);
        assert_eq!(on_disk(&fixture, "a"), b"file\n");
    }

    #[test]
    fn a_repository_without_commits_shows_stages_and_unstages() {
        let fixture = TempRepo::init();
        fixture.write_file(FILE, "a\nb\n");
        run(&fixture, FILE, Stage, hunks(&[0])).unwrap();

        let diff = displayed(&fixture, FILE, Unstage);
        assert_eq!((diff.additions, diff.kind), (2, FileChangeKind::Added));
        let line = DiffSelection::Lines(vec![(None, Some(2))]);
        run(&fixture, FILE, Unstage, line).unwrap();
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "a\n");
        run(&fixture, FILE, Unstage, hunks(&[0])).unwrap();
        assert_eq!(staged(&fixture, FILE), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_executable_bit_follows_the_file_into_the_index_and_back() {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture = TempRepo::init();
        fixture.commit_file("other.txt", "x\n", "base");
        fixture.write_file("run.sh", "#!/bin/sh\necho a\n");
        let script = fixture.path().join("run.sh");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        run(&fixture, "run.sh", Stage, hunks(&[0])).unwrap();
        assert_eq!(staged(&fixture, "run.sh").unwrap().0, 0o100755);
        fixture.repo().index().unwrap().read(true).unwrap();
        fixture.commit("script");

        fixture.write_file("run.sh", "#!/bin/sh\necho b\n");
        run(&fixture, "run.sh", Stage, hunks(&[0])).unwrap();
        assert_eq!(staged(&fixture, "run.sh").unwrap().0, 0o100755);

        std::fs::remove_file(&script).unwrap();
        run(&fixture, "run.sh", Discard, hunks(&[0])).unwrap();
        let mode = std::fs::metadata(&script).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_is_staged_and_unstaged_only_as_a_whole() {
        let fixture = TempRepo::init();
        fixture.commit_file("link", "a\nb\n", "base");
        std::fs::remove_file(fixture.path().join("link")).unwrap();
        std::os::unix::fs::symlink("target", fixture.path().join("link")).unwrap();

        let diff = displayed(&fixture, "link", Stage);
        let part = DiffSelection::Lines(vec![(Some(1), None)]);
        for action in [Stage, Discard] {
            assert!(run(&fixture, "link", action, part.clone()).is_err());
        }
        let all: Vec<usize> = (0..diff.hunks.len()).collect();
        run(&fixture, "link", Stage, hunks(&all)).unwrap();
        assert_eq!(
            staged(&fixture, "link").unwrap(),
            (0o120000, b"target".to_vec())
        );
        let all: Vec<usize> = (0..displayed(&fixture, "link", Unstage).hunks.len()).collect();
        run(&fixture, "link", Unstage, hunks(&all)).unwrap();
        assert_eq!(
            staged(&fixture, "link").unwrap(),
            (0o100644, b"a\nb\n".to_vec())
        );
    }

    #[test]
    fn a_conflicted_file_is_refused() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, "a\n", "base");
        let blob = fixture.repo().blob(b"a\n").unwrap();
        fixture.write_file(FILE, "b\n");
        let diff = displayed(&fixture, FILE, Stage);
        let mut index = fixture.repo().index().unwrap();
        let entry = |stage: u16| {
            let mut entry = bare_entry(Path::new(FILE), 0o100644, blob);
            entry.flags = stage << 12;
            entry
        };
        index.remove_path(Path::new(FILE)).unwrap();
        for stage in 1..=3 {
            index.add(&entry(stage)).unwrap();
        }
        index.write().unwrap();

        for action in [Stage, Discard] {
            let error = apply_partial_change(fixture.path(), &change(action, &diff, hunks(&[0])))
                .unwrap_err();
            assert!(error.to_string().contains("merge conflict"), "{error:#}");
        }
    }

    // ── Options and undo ──────────────────────────────────────────

    #[test]
    fn a_diff_that_leaves_whitespace_out_is_refused() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, "a\nb\n", "base");
        fixture.write_file(FILE, "a \nB\n");
        let options = DiffContentOptions {
            ignore_whitespace: IgnoreWhitespace::All,
            ..Default::default()
        };
        let request = PartialChange {
            options,
            ..change(
                Stage,
                &displayed_under(&fixture, FILE, Stage, options),
                hunks(&[0]),
            )
        };
        assert!(apply_partial_change(fixture.path(), &request).is_err());
        assert_eq!(staged_text(&fixture, FILE).unwrap(), "a\nb\n");
    }

    #[test]
    fn the_diff_is_read_the_way_it_was_displayed() {
        // Git's default algorithm keeps the braces and calls the unique line
        // moved; patience keeps the unique lines.
        let before = "{\none\n}\n{\nunique\n}\n";
        let after = "{\nunique\n}\n{\none\n}\n{\nmore\n}\n";
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, before, "base");
        fixture.write_file(FILE, after);
        let patience = DiffContentOptions {
            algorithm: DiffAlgorithm::Patience,
            context_lines: ContextLines::Zero,
            ..Default::default()
        };
        let shown = displayed_under(&fixture, FILE, Stage, patience);
        assert_ne!(
            all_changes(&shown),
            all_changes(&displayed(&fixture, FILE, Stage))
        );

        // Each hunk staged on its own from one displayed diff ends at the file.
        for index in 0..shown.hunks.len() {
            let request = PartialChange {
                options: patience,
                ..change(Stage, &shown, hunks(&[index]))
            };
            apply_partial_change(fixture.path(), &request).unwrap();
        }
        assert_eq!(staged_text(&fixture, FILE).unwrap(), after);
    }

    #[test]
    fn a_discard_can_be_undone_until_the_file_is_edited_again() {
        let fixture = TempRepo::init();
        fixture.commit_file(FILE, &numbered(&[]), "base");
        fixture.write_file(FILE, &numbered(&[2, 15]));
        let snapshots = run(&fixture, FILE, Discard, hunks(&[0])).unwrap();
        assert_eq!(on_disk(&fixture, FILE), numbered(&[15]).into_bytes());
        assert_eq!(staged_text(&fixture, FILE).unwrap(), numbered(&[]));

        restore_worktree_files(fixture.path(), &snapshots).unwrap();
        assert_eq!(on_disk(&fixture, FILE), numbered(&[2, 15]).into_bytes());
    }
}
