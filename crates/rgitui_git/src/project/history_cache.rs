use anyhow::{Context as _, Result};
use chrono::{TimeZone, Utc};
use git2::{Oid, Repository};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{CommitInfo, RefLabel, Signature};

/// Version 2 saves the whole loaded window under the commit list's own key.
/// A version 1 file sits under a different name and is never read, which is
/// what makes it a miss rather than an error. Version 3 commits carry their
/// `Co-authored-by` trailers, which version 2 saved empty; a version 2 file
/// is likewise under another name and never read.
const SCHEMA_VERSION: u32 = 3;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A commit list saved by an earlier run, still valid for the repository as it
/// is now.
pub(super) struct SavedHistory {
    pub commits: Vec<CommitInfo>,
    /// The commit limit the list was loaded with.
    pub limit: usize,
    pub has_more_commits: bool,
    pub default_branch: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct CacheFile {
    schema_version: u32,
    repo_identity: String,
    /// What the list depends on besides the limit: every ref, HEAD, replace
    /// refs, the shallow and graft files and the author filter. The same key
    /// the in-memory commit cache uses, so a list saved before
    /// `git fetch --unshallow` is never shown after it.
    history_key: u64,
    limit: usize,
    has_more_commits: bool,
    default_branch: Option<String>,
    commits: Vec<CachedCommit>,
}

#[derive(Serialize, Deserialize)]
struct CachedCommit {
    oid: String,
    short_id: String,
    summary: String,
    message: String,
    author: CachedSignature,
    committer: CachedSignature,
    co_authors: Vec<CachedSignature>,
    timestamp: i64,
    parent_oids: Vec<String>,
    refs: Vec<CachedRef>,
    is_signed: bool,
}

#[derive(Serialize, Deserialize)]
struct CachedSignature {
    name: String,
    email: String,
}

#[derive(Serialize, Deserialize)]
enum CachedRef {
    Head,
    LocalBranch(String),
    RemoteBranch(String),
    Tag(String),
}

/// The repository's common git directory, which every checkout of it shares.
fn repo_identity(repo: &Repository) -> String {
    let identity_path = repo
        .commondir()
        .canonicalize()
        .unwrap_or_else(|_| repo.commondir().to_path_buf());
    identity_path.to_string_lossy().into_owned()
}

fn identity_hash(identity: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    identity.hash(&mut hasher);
    hasher.finish()
}

/// A hash of every branch, remote-tracking branch and tag and where it points,
/// plus HEAD. Any commit, checkout, fetch, reset or tag change moves it.
pub(super) fn ref_state_fingerprint(repo: &Repository) -> u64 {
    let mut refs = Vec::new();
    if let Ok(iter) = repo.references() {
        for reference in iter.flatten() {
            let name = reference.name().unwrap_or("").to_owned();
            if name.starts_with("refs/heads/")
                || name.starts_with("refs/remotes/")
                || name.starts_with("refs/tags/")
            {
                refs.push((name, reference.target().map(|oid| oid.to_string())));
            }
        }
    }
    refs.sort();
    let mut hasher = DefaultHasher::new();
    let head = repo.head().ok();
    head.as_ref()
        .and_then(|head| head.target())
        .hash(&mut hasher);
    head.as_ref()
        .and_then(|head| head.name().ok())
        .hash(&mut hasher);
    repo.head_detached().unwrap_or(false).hash(&mut hasher);
    refs.hash(&mut hasher);
    hasher.finish()
}

/// One file per repository, rewritten in place as the loaded window changes.
fn cache_path(root: &Path, identity: &str) -> PathBuf {
    root.join(format!(
        "v{}-{:016x}.json",
        SCHEMA_VERSION,
        identity_hash(identity)
    ))
}

/// Where the app keeps saved histories.
pub(super) fn cache_root() -> PathBuf {
    rgitui_settings::cache_dir().join("history")
}

/// The commit list saved under `root` for `repo`, if one exists and was saved
/// under `history_key`. A missing, corrupt, older-schema or stale file is a
/// miss, and the caller runs `git log` as it would have without one.
pub(super) fn load(root: &Path, repo: &Repository, history_key: u64) -> Option<SavedHistory> {
    let identity = repo_identity(repo);
    let path = cache_path(root, &identity);
    let bytes = std::fs::read(&path).ok()?;
    let parsed: CacheFile = match serde_json::from_slice(&bytes) {
        Ok(parsed) => parsed,
        Err(_) => {
            let _ = std::fs::remove_file(path);
            return None;
        }
    };
    hydrate(parsed, &identity, history_key)
}

fn hydrate(parsed: CacheFile, identity: &str, history_key: u64) -> Option<SavedHistory> {
    if parsed.schema_version != SCHEMA_VERSION
        || parsed.repo_identity != identity
        || parsed.history_key != history_key
    {
        return None;
    }
    let commits: Vec<CommitInfo> = parsed
        .commits
        .into_iter()
        .map(CachedCommit::into_commit)
        .collect::<Option<Vec<_>>>()?;
    Some(SavedHistory {
        commits,
        limit: parsed.limit,
        has_more_commits: parsed.has_more_commits,
        default_branch: parsed.default_branch,
    })
}

/// The commit list to save, and what it was loaded under.
pub(super) struct HistoryToSave<'a> {
    pub history_key: u64,
    pub limit: usize,
    pub commits: &'a [CommitInfo],
    pub has_more_commits: bool,
    pub default_branch: Option<&'a str>,
}

/// Save `history` for `repo` under `root`, replacing whatever was saved
/// before. Written to a temporary file and renamed into place, so a reader
/// never sees half a file.
pub(super) fn store(root: &Path, repo: &Repository, history: &HistoryToSave<'_>) -> Result<()> {
    store_in(root, &repo_identity(repo), history)
}

fn store_in(root: &Path, identity: &str, history: &HistoryToSave<'_>) -> Result<()> {
    let path = cache_path(root, identity);
    let cache = CacheFile {
        schema_version: SCHEMA_VERSION,
        repo_identity: identity.to_owned(),
        history_key: history.history_key,
        limit: history.limit,
        has_more_commits: history.has_more_commits,
        default_branch: history.default_branch.map(str::to_owned),
        commits: history
            .commits
            .iter()
            .map(CachedCommit::from_commit)
            .collect(),
    };
    let bytes = serde_json::to_vec(&cache)?;
    rgitui_settings::create_private_dir_all(root)?;
    let temp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    rgitui_settings::write_private_file(&temp, &bytes)?;
    match std::fs::rename(&temp, &path) {
        Ok(()) => {
            prune_other_files(&path, identity);
            Ok(())
        }
        Err(error) => {
            let _ = std::fs::remove_file(temp);
            Err(error).context("Failed to atomically publish history cache")
        }
    }
}

/// Remove this repository's other saved histories: files from an older schema,
/// which named one file per ref state and so accumulated.
fn prune_other_files(current: &Path, identity: &str) {
    let Some(parent) = current.parent() else {
        return;
    };
    let marker = format!("-{:016x}", identity_hash(identity));
    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path != current
                && path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .is_some_and(|value| {
                        value.starts_with('v')
                            && value.contains(&marker)
                            && value.ends_with(".json")
                    })
            {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

impl CachedCommit {
    fn from_commit(commit: &CommitInfo) -> Self {
        Self {
            oid: commit.oid.to_string(),
            short_id: commit.short_id.clone(),
            summary: commit.summary.clone(),
            message: commit.message.clone(),
            author: CachedSignature::from_signature(&commit.author),
            committer: CachedSignature::from_signature(&commit.committer),
            co_authors: commit
                .co_authors
                .iter()
                .map(CachedSignature::from_signature)
                .collect(),
            timestamp: commit.time.timestamp(),
            parent_oids: commit.parent_oids.iter().map(ToString::to_string).collect(),
            refs: commit.refs.iter().map(CachedRef::from_ref).collect(),
            is_signed: commit.is_signed,
        }
    }

    fn into_commit(self) -> Option<CommitInfo> {
        Some(CommitInfo {
            oid: Oid::from_str(&self.oid).ok()?,
            short_id: self.short_id,
            summary: self.summary,
            message: self.message,
            author: self.author.into_signature(),
            committer: self.committer.into_signature(),
            co_authors: self
                .co_authors
                .into_iter()
                .map(CachedSignature::into_signature)
                .collect(),
            time: Utc.timestamp_opt(self.timestamp, 0).single()?,
            parent_oids: self
                .parent_oids
                .iter()
                .map(|oid| Oid::from_str(oid).ok())
                .collect::<Option<Vec<_>>>()?,
            refs: self.refs.into_iter().map(CachedRef::into_ref).collect(),
            is_signed: self.is_signed,
        })
    }
}

impl CachedSignature {
    fn from_signature(signature: &Signature) -> Self {
        Self {
            name: signature.name.clone(),
            email: signature.email.clone(),
        }
    }
    fn into_signature(self) -> Signature {
        Signature {
            name: self.name,
            email: self.email,
        }
    }
}

impl CachedRef {
    fn from_ref(label: &RefLabel) -> Self {
        match label {
            RefLabel::Head => Self::Head,
            RefLabel::LocalBranch(name) => Self::LocalBranch(name.clone()),
            RefLabel::RemoteBranch(name) => Self::RemoteBranch(name.clone()),
            RefLabel::Tag(name) => Self::Tag(name.clone()),
        }
    }
    fn into_ref(self) -> RefLabel {
        match self {
            Self::Head => RefLabel::Head,
            Self::LocalBranch(name) => RefLabel::LocalBranch(name),
            Self::RemoteBranch(name) => RefLabel::RemoteBranch(name),
            Self::Tag(name) => RefLabel::Tag(name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;
    use std::time::{Duration, Instant};

    fn commit(index: usize) -> CommitInfo {
        let oid = Oid::from_bytes(&[index as u8; 20]).unwrap();
        CommitInfo {
            oid,
            short_id: oid.to_string()[..7].to_owned(),
            summary: format!("commit {index}"),
            message: format!("commit {index}\n\nbody"),
            author: Signature {
                name: "Test".into(),
                email: "test@example.com".into(),
            },
            committer: Signature {
                name: "Test".into(),
                email: "test@example.com".into(),
            },
            co_authors: Vec::new(),
            time: Utc.timestamp_opt(index as i64, 0).single().unwrap(),
            parent_oids: Vec::new(),
            refs: if index == 0 {
                vec![RefLabel::Head]
            } else {
                Vec::new()
            },
            is_signed: false,
        }
    }

    fn encoded(count: usize, history_key: u64) -> Vec<u8> {
        let file = CacheFile {
            schema_version: SCHEMA_VERSION,
            repo_identity: "repo".into(),
            history_key,
            limit: 1_000,
            has_more_commits: true,
            default_branch: Some("main".into()),
            commits: (0..count)
                .map(|index| CachedCommit::from_commit(&commit(index)))
                .collect(),
        };
        serde_json::to_vec(&file).unwrap()
    }

    #[test]
    fn cache_round_trip_hydrates_commit_metadata() {
        let parsed: CacheFile = serde_json::from_slice(&encoded(3, 7)).unwrap();
        let hydrated = hydrate(parsed, "repo", 7).unwrap();
        assert_eq!(hydrated.commits.len(), 3);
        assert_eq!(hydrated.limit, 1_000);
        assert_eq!(hydrated.commits[0].summary, "commit 0");
        assert!(matches!(
            hydrated.commits[0].refs.as_slice(),
            [RefLabel::Head]
        ));
        assert_eq!(hydrated.default_branch.as_deref(), Some("main"));
    }

    #[test]
    fn corrupt_cache_falls_back_silently() {
        assert!(serde_json::from_slice::<CacheFile>(b"not json").is_err());
    }

    #[test]
    fn history_key_and_schema_invalidate_cache() {
        let parsed: CacheFile = serde_json::from_slice(&encoded(1, 7)).unwrap();
        assert!(hydrate(parsed, "repo", 8).is_none());
        let mut parsed: CacheFile = serde_json::from_slice(&encoded(1, 7)).unwrap();
        parsed.schema_version += 1;
        assert!(hydrate(parsed, "repo", 7).is_none());
        let parsed: CacheFile = serde_json::from_slice(&encoded(1, 7)).unwrap();
        assert!(hydrate(parsed, "another repo", 7).is_none());
    }

    /// A file written by schema 1: no history key, no limit, keyed on the
    /// refs alone. It must never be shown, whatever it holds.
    #[test]
    fn a_version_one_file_is_a_miss() {
        let v1 = serde_json::json!({
            "schema_version": 1,
            "repo_identity": "repo",
            "ref_fingerprint": 7,
            "has_more_commits": true,
            "default_branch": "main",
            "commits": [],
        });
        assert!(serde_json::from_value::<CacheFile>(v1).is_err());

        let mut parsed: CacheFile = serde_json::from_slice(&encoded(1, 7)).unwrap();
        parsed.schema_version = 1;
        assert!(hydrate(parsed, "repo", 7).is_none());
    }

    /// Version 2 saved every commit without its co-authors, so its commits
    /// must be loaded again rather than shown without agent attribution.
    #[test]
    fn a_version_two_file_is_a_miss() {
        let mut parsed: CacheFile = serde_json::from_slice(&encoded(1, 7)).unwrap();
        parsed.schema_version = 2;
        assert!(hydrate(parsed, "repo", 7).is_none());
    }

    #[test]
    fn a_saved_history_is_read_back_under_its_key_only() {
        let temp = tempfile::TempDir::new().unwrap();
        let commits: Vec<CommitInfo> = (0..3).map(commit).collect();
        store_in(
            temp.path(),
            "repo",
            &HistoryToSave {
                history_key: 42,
                limit: 3,
                commits: &commits,
                has_more_commits: false,
                default_branch: None,
            },
        )
        .unwrap();

        let path = cache_path(temp.path(), "repo");
        let parsed: CacheFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let restored = hydrate(parsed, "repo", 42).unwrap();
        assert_eq!(restored.commits.len(), 3, "the whole window is saved");
        assert!(!restored.has_more_commits);

        let parsed: CacheFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(hydrate(parsed, "repo", 43).is_none());
    }

    #[test]
    fn fingerprint_changes_when_head_branch_name_changes_at_same_oid() {
        let fixture = TempRepo::init();
        let oid = fixture.commit("initial");
        let repo = fixture.repo();
        repo.reference("refs/heads/other", oid, true, "test")
            .unwrap();
        let main = ref_state_fingerprint(repo);
        repo.set_head("refs/heads/other").unwrap();
        let other = ref_state_fingerprint(repo);
        assert_ne!(main, other);
    }

    #[test]
    fn invalid_parent_oid_rejects_entire_cache() {
        let mut parsed: CacheFile = serde_json::from_slice(&encoded(2, 7)).unwrap();
        parsed.commits[1].parent_oids.push("not-an-oid".into());
        assert!(hydrate(parsed, "repo", 7).is_none());
    }

    #[test]
    fn saving_removes_the_repository_s_older_files_only() {
        let temp = tempfile::TempDir::new().unwrap();
        let marker = format!("{:016x}", identity_hash("repo"));
        let old = temp.path().join(format!("v1-{marker}-111.json"));
        let unrelated = temp.path().join("v1-0000000000000000-111.json");
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(&unrelated, b"other").unwrap();

        store_in(
            temp.path(),
            "repo",
            &HistoryToSave {
                history_key: 1,
                limit: 1,
                commits: &[commit(0)],
                has_more_commits: false,
                default_branch: None,
            },
        )
        .unwrap();

        assert!(!old.exists());
        assert!(cache_path(temp.path(), "repo").exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn hydration_of_one_thousand_commits_is_fast() {
        let bytes = encoded(1_000, 7);
        let started = Instant::now();
        let parsed: CacheFile = serde_json::from_slice(&bytes).unwrap();
        let hydrated = hydrate(parsed, "repo", 7).unwrap();
        assert_eq!(hydrated.commits.len(), 1_000);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn stored_history_file_and_new_directory_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("history");
        store_in(
            &root,
            "repo",
            &HistoryToSave {
                history_key: 1,
                limit: 1,
                commits: &[commit(0)],
                has_more_commits: false,
                default_branch: None,
            },
        )
        .unwrap();
        let path = cache_path(&root, "repo");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}
