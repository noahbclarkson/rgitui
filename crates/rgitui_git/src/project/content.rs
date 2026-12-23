//! Reading a file's bytes at a revision.
//!
//! A diff says which lines changed; the viewers that show a whole file, a
//! rendered document or an image need the content itself, on one side of the
//! change or both. Everything here is synchronous libgit2 and filesystem work
//! and belongs on a background thread.
//!
//! Sizes are checked before any bytes are read — the object header for a blob,
//! the file metadata for the working tree — so a version over the caller's
//! limit costs a lookup, never an allocation.

use std::hash::{Hash as _, Hasher as _};
use std::path::{Component, Path};

use anyhow::{Context as _, Result};
use git2::{ObjectType, Oid, Repository};

/// How much of a file is examined to decide whether it is binary, matching
/// git's own heuristic of looking for a NUL near the start.
const BINARY_SNIFF_BYTES: usize = 8000;

/// Mode bits of an index entry that is a submodule link rather than a blob.
const GITLINK_MODE: u32 = 0o160000;

/// Where a version of a file lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FileRevision {
    /// The file on disk in the working tree.
    Worktree,
    /// The staged blob.
    Index,
    /// The blob in `HEAD`'s tree. Nothing in a repository with no commits.
    Head,
    /// The blob in this commit's tree.
    Commit(Oid),
    /// The blob in this commit's first parent. Nothing for a root commit.
    FirstParentOf(Oid),
}

/// One version of a file, as far as it could be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileVersion {
    /// The file does not exist at this revision.
    Missing,
    /// The path names something with no bytes of its own to show: a submodule
    /// link or a directory.
    NotAFile,
    /// The content is larger than the caller's limit and was not read.
    TooLarge { size: u64 },
    /// The content. `binary` is git's heuristic — a NUL byte near the start.
    Loaded { bytes: Vec<u8>, binary: bool },
}

impl FileVersion {
    /// The size in bytes, where the version exists as a file.
    pub fn size(&self) -> Option<u64> {
        match self {
            FileVersion::Loaded { bytes, .. } => Some(bytes.len() as u64),
            FileVersion::TooLarge { size } => Some(*size),
            FileVersion::Missing | FileVersion::NotAFile => None,
        }
    }

    /// The bytes, when they were read.
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            FileVersion::Loaded { bytes, .. } => Some(bytes),
            _ => None,
        }
    }

    fn loaded(bytes: Vec<u8>) -> Self {
        let binary = is_binary(&bytes);
        FileVersion::Loaded { bytes, binary }
    }
}

/// Something that changes when the content of `path` does, to tell without
/// reading it whether an image or a binary file has to be read again: the
/// blob staged for it, and unless `staged`, the size and time of the file on
/// disk.
pub fn content_stamp(repo_path: &Path, path: &Path, staged: bool) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let blob = Repository::open(repo_path)
        .and_then(|repo| repo.index())
        .ok()
        .and_then(|index| index.get_path(path, 0))
        .map(|entry| entry.id);
    blob.hash(&mut hasher);
    if !staged {
        let on_disk = std::fs::symlink_metadata(repo_path.join(path))
            .ok()
            .map(|metadata| (metadata.len(), metadata.modified().ok()));
        on_disk.hash(&mut hasher);
    }
    hasher.finish()
}

/// Both sides of a change to one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileVersions {
    /// The content the change started from, or [`FileVersion::Missing`] when
    /// no old side was asked for.
    pub old: FileVersion,
    /// The content the change produced.
    pub new: FileVersion,
    /// The file's mode before and after, when both are known and differ.
    pub mode_change: Option<(u32, u32)>,
}

/// Whether `bytes` look like binary content to git.
pub fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF_BYTES).any(|byte| *byte == 0)
}

/// Read `file_path` (relative to the repository root) at `old` and `new`,
/// leaving out any version larger than `max_bytes`.
///
/// A side passed as `None` comes back [`FileVersion::Missing`].
pub fn read_file_versions(
    repo_path: &Path,
    file_path: &Path,
    old: Option<&FileRevision>,
    new: Option<&FileRevision>,
    max_bytes: u64,
) -> Result<FileVersions> {
    anyhow::ensure!(
        is_plain_relative(file_path),
        "'{}' is not a path inside the repository",
        file_path.display()
    );
    let repo = Repository::open(repo_path)
        .with_context(|| format!("opening the repository at {}", repo_path.display()))?;
    let read = |revision: Option<&FileRevision>| match revision {
        Some(revision) => read_version(&repo, file_path, revision, max_bytes),
        None => Ok(FileVersion::Missing),
    };
    let mode = |revision: Option<&FileRevision>| read_mode(&repo, file_path, revision?);
    let mode_change = mode(old)
        .zip(mode(new))
        .filter(|(old_mode, new_mode)| old_mode != new_mode);
    Ok(FileVersions {
        old: read(old)?,
        new: read(new)?,
        mode_change,
    })
}

/// The mode git records for `file_path` at `revision`. `None` where there is
/// no file, or, on a system without an executable bit, for one on disk.
fn read_mode(repo: &Repository, file_path: &Path, revision: &FileRevision) -> Option<u32> {
    let in_tree = |tree: git2::Tree| {
        tree.get_path(file_path)
            .ok()
            .filter(|entry| entry.kind() != Some(ObjectType::Tree))
            .map(|entry| entry.filemode() as u32)
    };
    match revision {
        FileRevision::Worktree => worktree_mode(&repo.workdir()?.join(file_path)),
        FileRevision::Index => Some(repo.index().ok()?.get_path(file_path, 0)?.mode),
        FileRevision::Head => in_tree(repo.head().ok()?.peel_to_tree().ok()?),
        FileRevision::Commit(oid) => in_tree(repo.find_commit(*oid).ok()?.tree().ok()?),
        FileRevision::FirstParentOf(oid) => {
            in_tree(repo.find_commit(*oid).ok()?.parent(0).ok()?.tree().ok()?)
        }
    }
}

#[cfg(unix)]
fn worktree_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt as _;
    let metadata = std::fs::symlink_metadata(path).ok()?;
    Some(if metadata.file_type().is_symlink() {
        0o120000
    } else if metadata.permissions().mode() & 0o100 != 0 {
        0o100755
    } else {
        0o100644
    })
}

#[cfg(not(unix))]
fn worktree_mode(_path: &Path) -> Option<u32> {
    None
}

/// Whether `path` stays inside the directory it is joined to: relative, and
/// made only of ordinary components.
fn is_plain_relative(path: &Path) -> bool {
    path.components()
        .all(|component| matches!(component, Component::Normal(_)))
        && path.components().next().is_some()
}

fn read_version(
    repo: &Repository,
    file_path: &Path,
    revision: &FileRevision,
    max_bytes: u64,
) -> Result<FileVersion> {
    match revision {
        FileRevision::Worktree => read_worktree(repo, file_path, max_bytes),
        FileRevision::Index => {
            let index = repo.index()?;
            match index.get_path(file_path, 0) {
                Some(entry) if entry.mode == GITLINK_MODE => Ok(FileVersion::NotAFile),
                Some(entry) => read_blob(repo, entry.id, max_bytes),
                None => Ok(FileVersion::Missing),
            }
        }
        FileRevision::Head => match repo.head().ok().and_then(|head| head.peel_to_tree().ok()) {
            Some(tree) => read_tree_entry(repo, &tree, file_path, max_bytes),
            None => Ok(FileVersion::Missing),
        },
        FileRevision::Commit(oid) => {
            let tree = repo.find_commit(*oid)?.tree()?;
            read_tree_entry(repo, &tree, file_path, max_bytes)
        }
        FileRevision::FirstParentOf(oid) => {
            let commit = repo.find_commit(*oid)?;
            if commit.parent_count() == 0 {
                return Ok(FileVersion::Missing);
            }
            let tree = commit.parent(0)?.tree()?;
            read_tree_entry(repo, &tree, file_path, max_bytes)
        }
    }
}

fn read_tree_entry(
    repo: &Repository,
    tree: &git2::Tree,
    file_path: &Path,
    max_bytes: u64,
) -> Result<FileVersion> {
    let entry = match tree.get_path(file_path) {
        Ok(entry) => entry,
        Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(FileVersion::Missing),
        Err(error) => return Err(error.into()),
    };
    match entry.kind() {
        Some(ObjectType::Blob) => read_blob(repo, entry.id(), max_bytes),
        _ => Ok(FileVersion::NotAFile),
    }
}

fn read_blob(repo: &Repository, oid: Oid, max_bytes: u64) -> Result<FileVersion> {
    // The header carries the size without inflating the object.
    let (size, _) = repo.odb()?.read_header(oid)?;
    let size = size as u64;
    if size > max_bytes {
        return Ok(FileVersion::TooLarge { size });
    }
    let blob = repo.find_blob(oid)?;
    Ok(FileVersion::loaded(blob.content().to_vec()))
}

fn read_worktree(repo: &Repository, file_path: &Path, max_bytes: u64) -> Result<FileVersion> {
    let workdir = repo
        .workdir()
        .context("this repository has no working tree to read files from")?;
    let full_path = workdir.join(file_path);
    let metadata = match std::fs::symlink_metadata(&full_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FileVersion::Missing)
        }
        Err(error) => return Err(error).context(format!("reading {}", full_path.display())),
    };
    if metadata.file_type().is_symlink() {
        // Git stores a link as its target path, and following one could read a
        // file outside the repository.
        let target = std::fs::read_link(&full_path)?;
        return Ok(FileVersion::loaded(
            target.to_string_lossy().into_owned().into_bytes(),
        ));
    }
    if !metadata.is_file() {
        return Ok(FileVersion::NotAFile);
    }
    if metadata.len() > max_bytes {
        return Ok(FileVersion::TooLarge {
            size: metadata.len(),
        });
    }
    let bytes =
        std::fs::read(&full_path).with_context(|| format!("reading {}", full_path.display()))?;
    Ok(FileVersion::loaded(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    const LIMIT: u64 = 1024;

    fn read(repo: &TempRepo, path: &str, revision: FileRevision) -> FileVersion {
        read_file_versions(repo.path(), Path::new(path), None, Some(&revision), LIMIT)
            .expect("read")
            .new
    }

    #[cfg(unix)]
    #[test]
    fn a_mode_change_is_reported_with_the_content() {
        use std::os::unix::fs::PermissionsExt as _;
        let repo = TempRepo::init();
        repo.commit_file("run.sh", "echo\n", "add");
        let change = || {
            read_file_versions(
                repo.path(),
                Path::new("run.sh"),
                Some(&FileRevision::Index),
                Some(&FileRevision::Worktree),
                LIMIT,
            )
            .expect("read")
            .mode_change
        };
        assert_eq!(change(), None);
        std::fs::set_permissions(
            repo.path().join("run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert_eq!(change(), Some((0o100644, 0o100755)));
    }

    fn text(version: &FileVersion) -> &str {
        std::str::from_utf8(version.bytes().expect("loaded")).expect("utf-8")
    }

    #[test]
    fn each_revision_reads_its_own_version_of_the_file() {
        let repo = TempRepo::init();
        let first = repo.commit_file("notes/a.txt", "committed first\n", "first");
        let second = repo.commit_file("notes/a.txt", "committed second\n", "second");
        repo.write_file("notes/a.txt", "staged\n");
        repo.stage("notes/a.txt");
        repo.write_file("notes/a.txt", "on disk\n");

        assert_eq!(
            text(&read(&repo, "notes/a.txt", FileRevision::Worktree)),
            "on disk\n"
        );
        assert_eq!(
            text(&read(&repo, "notes/a.txt", FileRevision::Index)),
            "staged\n"
        );
        assert_eq!(
            text(&read(&repo, "notes/a.txt", FileRevision::Head)),
            "committed second\n"
        );
        assert_eq!(
            text(&read(&repo, "notes/a.txt", FileRevision::Commit(first))),
            "committed first\n"
        );
        assert_eq!(
            text(&read(
                &repo,
                "notes/a.txt",
                FileRevision::FirstParentOf(second)
            )),
            "committed first\n"
        );
    }

    #[test]
    fn both_sides_come_back_from_one_call() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "before\n", "first");
        let second = repo.commit_file("a.txt", "after\n", "second");

        let versions = read_file_versions(
            repo.path(),
            Path::new("a.txt"),
            Some(&FileRevision::FirstParentOf(second)),
            Some(&FileRevision::Commit(second)),
            LIMIT,
        )
        .expect("read");

        assert_eq!(text(&versions.old), "before\n");
        assert_eq!(text(&versions.new), "after\n");
    }

    #[test]
    fn a_file_absent_from_a_revision_is_missing_rather_than_an_error() {
        let repo = TempRepo::init();
        let first = repo.commit_file("a.txt", "a\n", "first");
        let second = repo.commit_file("b.txt", "b\n", "second");

        assert_eq!(
            read(&repo, "b.txt", FileRevision::Commit(first)),
            FileVersion::Missing
        );
        assert_eq!(
            read(&repo, "b.txt", FileRevision::FirstParentOf(second)),
            FileVersion::Missing
        );
        assert_eq!(
            read(&repo, "nope.txt", FileRevision::Worktree),
            FileVersion::Missing
        );
        assert_eq!(
            read(&repo, "nope.txt", FileRevision::Index),
            FileVersion::Missing
        );
    }

    #[test]
    fn a_root_commit_and_an_unborn_head_have_no_older_version() {
        let repo = TempRepo::init();
        repo.write_file(
            "a.txt", "x
",
        );
        assert_eq!(
            read(&repo, "a.txt", FileRevision::Head),
            FileVersion::Missing
        );

        let root = repo.commit_file(
            "a.txt", "x
", "root",
        );
        assert_eq!(
            read(&repo, "a.txt", FileRevision::FirstParentOf(root)),
            FileVersion::Missing
        );
    }

    #[test]
    fn content_over_the_limit_is_measured_but_not_read() {
        let repo = TempRepo::init();
        let big = "x".repeat(LIMIT as usize + 1);
        let commit = repo.commit_file("big.txt", &big, "big");
        repo.write_file("big.txt", &format!("{big}y"));

        assert_eq!(
            read(&repo, "big.txt", FileRevision::Commit(commit)),
            FileVersion::TooLarge { size: LIMIT + 1 }
        );
        assert_eq!(
            read(&repo, "big.txt", FileRevision::Worktree),
            FileVersion::TooLarge { size: LIMIT + 2 }
        );
        // Exactly at the limit is still read.
        let at_limit = "x".repeat(LIMIT as usize);
        let commit = repo.commit_file("fits.txt", &at_limit, "fits");
        assert_eq!(
            read(&repo, "fits.txt", FileRevision::Commit(commit)).size(),
            Some(LIMIT)
        );
    }

    #[test]
    fn binary_content_is_flagged_and_text_is_not() {
        let repo = TempRepo::init();
        repo.write_file_bytes("image.bin", &[0x89, b'P', b'N', b'G', 0, 1, 2, 3]);
        repo.write_file("plain.txt", "héllo\n");

        assert!(matches!(
            read(&repo, "image.bin", FileRevision::Worktree),
            FileVersion::Loaded { binary: true, .. }
        ));
        assert!(matches!(
            read(&repo, "plain.txt", FileRevision::Worktree),
            FileVersion::Loaded { binary: false, .. }
        ));
    }

    #[test]
    fn a_directory_is_not_a_file() {
        let repo = TempRepo::init();
        let commit = repo.commit_file("dir/inner.txt", "x\n", "nested");

        assert_eq!(
            read(&repo, "dir", FileRevision::Worktree),
            FileVersion::NotAFile
        );
        assert_eq!(
            read(&repo, "dir", FileRevision::Commit(commit)),
            FileVersion::NotAFile
        );
    }

    #[test]
    fn paths_that_leave_the_repository_are_refused() {
        let repo = TempRepo::init();
        for path in ["../outside.txt", "a/../../outside.txt", ""] {
            let result = read_file_versions(
                repo.path(),
                Path::new(path),
                None,
                Some(&FileRevision::Worktree),
                LIMIT,
            );
            assert!(result.is_err(), "{path:?} should be refused");
        }
        let absolute = repo.path().join("a.txt");
        assert!(read_file_versions(
            repo.path(),
            &absolute,
            None,
            Some(&FileRevision::Worktree),
            LIMIT
        )
        .is_err());
    }

    #[test]
    fn an_unrequested_side_is_missing() {
        let repo = TempRepo::init();
        repo.write_file("a.txt", "x\n");
        let versions = read_file_versions(
            repo.path(),
            Path::new("a.txt"),
            None,
            Some(&FileRevision::Worktree),
            LIMIT,
        )
        .expect("read");
        assert_eq!(versions.old, FileVersion::Missing);
    }
}
