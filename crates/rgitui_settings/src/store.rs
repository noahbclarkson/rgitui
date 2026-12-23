//! Reading and writing `settings.json`.
//!
//! The file outlives any one version of the app and can be open in several
//! instances at once, so neither direction treats it as this process's own.
//! Loading keeps every value it understands and names the ones it does not.
//! Saving reads the file again and changes only what this process changed.

use crate::AppSettings;
use serde_json::{Map, Value};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Something about the settings the user has to be told at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadWarning {
    /// These values were not understood, so their defaults are in use. The
    /// file keeps them until the user changes the setting.
    InvalidValues(Vec<String>),
    /// `ai.provider` names no provider, so `using` is.
    UnknownAiProvider { value: String, using: &'static str },
    /// The file is not JSON. `backup` is where it was moved, if it could be.
    Corrupt { backup: Option<PathBuf> },
    /// The file could not be read. It is left as it is.
    Unreadable { path: PathBuf, error: String },
    /// Credentials an older version kept in the file could not be moved to
    /// the keychain, and are still in it.
    SecretsLeftInFile(crate::SecretError),
}

/// What the settings file held.
#[derive(Debug)]
pub(crate) enum StoredFile {
    Missing,
    Settings(Value),
    /// Read, but not a JSON object.
    Corrupt,
    Unreadable(std::io::Error),
}

pub(crate) fn read_file(path: &Path) -> StoredFile {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return StoredFile::Missing,
        Err(error) => return StoredFile::Unreadable(error),
    };
    // Windows editors may start the file with a byte order mark.
    let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    match serde_json::from_slice::<Value>(json) {
        Ok(value @ Value::Object(_)) => StoredFile::Settings(value),
        _ => StoredFile::Corrupt,
    }
}

/// Moves a file that is not JSON out of the way, so the user can recover what
/// is in it. Returns where it went.
pub(crate) fn set_aside_corrupt_file(path: &Path) -> std::io::Result<PathBuf> {
    let target = resolve_link(path);
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_string());
    // No `:` in the stamp: Windows does not allow one in a file name.
    let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S");
    let backup = target.with_file_name(format!("{name}.corrupt-{stamp}"));
    std::fs::rename(&target, &backup)?;
    Ok(backup)
}

/// The settings in `stored`, and the paths of the values that were left out
/// because they are not what this version expects.
pub(crate) fn parse_settings(stored: &Value) -> (AppSettings, Vec<String>) {
    let parse = |value: &Value| serde_json::from_value::<AppSettings>(value.clone());
    if let Ok(settings) = parse(stored) {
        return (settings, Vec::new());
    }
    let mut dropped = Vec::new();
    let settings = salvage(stored, &|value| parse(value).is_ok(), "", &mut dropped)
        .and_then(|value| parse(&value).ok())
        .unwrap_or_default();
    (settings, dropped)
}

/// The largest part of `value` that `accepts` takes, or `None` when there is
/// none. Records the path of everything left out.
fn salvage(
    value: &Value,
    accepts: &dyn Fn(&Value) -> bool,
    path: &str,
    dropped: &mut Vec<String>,
) -> Option<Value> {
    if accepts(value) {
        return Some(value.clone());
    }
    match value {
        Value::Object(fields) if accepts(&Value::Object(Map::new())) => {
            let mut kept = Map::new();
            for (key, field) in fields {
                let with = |field: &Value| {
                    let mut fields = kept.clone();
                    fields.insert(key.clone(), field.clone());
                    Value::Object(fields)
                };
                let found = salvage(
                    field,
                    &|field| accepts(&with(field)),
                    &join_path(path, key),
                    dropped,
                );
                if let Some(field) = found {
                    kept.insert(key.clone(), field);
                }
            }
            Some(Value::Object(kept))
        }
        // Some fields are required, so they cannot be tried one at a time:
        // look for the one that, left out or repaired, makes the rest valid.
        Value::Object(fields) => {
            for (key, field) in fields {
                let with = |field: &Value| {
                    let mut fields = fields.clone();
                    fields.insert(key.clone(), field.clone());
                    Value::Object(fields)
                };
                let mut inner = Vec::new();
                if let Some(field) = salvage(
                    field,
                    &|field| accepts(&with(field)),
                    &join_path(path, key),
                    &mut inner,
                ) {
                    dropped.append(&mut inner);
                    return Some(with(&field));
                }
                let mut without = fields.clone();
                without.remove(key);
                let without = Value::Object(without);
                if accepts(&without) {
                    dropped.push(join_path(path, key));
                    return Some(without);
                }
            }
            dropped.push(path.to_string());
            None
        }
        Value::Array(items) if accepts(&Value::Array(Vec::new())) => {
            let mut kept = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let found = salvage(
                    item,
                    &|item| accepts(&Value::Array(vec![item.clone()])),
                    &format!("{path}[{index}]"),
                    dropped,
                );
                kept.extend(found);
            }
            Some(Value::Array(kept))
        }
        _ => {
            dropped.push(path.to_string());
            None
        }
    }
}

fn join_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

/// `settings` as they are written. Goes through text rather than `to_value`,
/// which widens an `f32` such as 0.3 to 0.30000001192092896.
pub(crate) fn to_json(settings: &AppSettings) -> serde_json::Result<Value> {
    serde_json::from_str(&serde_json::to_string(settings)?)
}

/// The file to write: `disk` with the changes between `base`, which this
/// process last read or wrote, and `settings`, which it has now.
fn merge_settings(base: &Value, current: &Value, mut disk: Value, settings: &AppSettings) -> Value {
    replace_legacy_keys(&mut disk, settings);
    let mut merged = merge(base, current, disk);
    if base.get(RECENT_REPOS) != current.get(RECENT_REPOS) {
        if let Some(recents) = merged.get_mut(RECENT_REPOS).and_then(Value::as_array_mut) {
            recents.truncate(settings.max_recent_repos);
        }
    }
    merged
}

const RECENT_REPOS: &str = "recent_repos";

fn merge(base: &Value, current: &Value, disk: Value) -> Value {
    if base == current {
        return disk;
    }
    match (current, disk) {
        (Value::Object(now), Value::Object(mut disk)) => {
            let empty = Map::new();
            let was = base.as_object().unwrap_or(&empty);
            for (key, value) in now {
                let before = was.get(key).unwrap_or(&Value::Null);
                if was.contains_key(key) && before == value {
                    continue;
                }
                let stored = disk.get(key).cloned().unwrap_or(Value::Null);
                let merged = if key == RECENT_REPOS {
                    merge_recent(before, value, stored)
                } else {
                    merge(before, value, stored)
                };
                disk.insert(key.clone(), merged);
            }
            for key in was.keys().filter(|key| !now.contains_key(*key)) {
                disk.remove(key);
            }
            Value::Object(disk)
        }
        (Value::Array(now), Value::Array(disk)) => {
            let was = base.as_array().map(Vec::as_slice).unwrap_or_default();
            if now.iter().chain(was).all(|item| item_id(item).is_some()) {
                Value::Array(merge_items(was, now, disk))
            } else {
                current.clone()
            }
        }
        // `Null` for a value the file does not have: take all of ours. For
        // one `current` still matches, the caller never gets here.
        _ => current.clone(),
    }
}

fn item_id(item: &Value) -> Option<&str> {
    item.get("id")?.as_str()
}

fn find_item<'a>(items: &'a [Value], id: &str) -> Option<&'a Value> {
    items.iter().find(|item| item_id(item) == Some(id))
}

/// Merges a list whose elements are told apart by an `id`: workspaces and
/// accounts. An element another instance added is kept, one it removed stays
/// removed unless this process changed it, and one removed here goes.
fn merge_items(was: &[Value], now: &[Value], disk: Vec<Value>) -> Vec<Value> {
    let mut merged = Vec::new();
    for item in now {
        let id = item_id(item).unwrap_or_default();
        let before = find_item(was, id);
        match (find_item(&disk, id), before) {
            (Some(stored), before) => {
                merged.push(merge(before.unwrap_or(&Value::Null), item, stored.clone()))
            }
            (None, Some(before)) if before == item => {}
            (None, _) => merged.push(item.clone()),
        }
    }
    merged.extend(disk.into_iter().filter(|item| {
        item_id(item).is_none_or(|id| find_item(now, id).is_none() && find_item(was, id).is_none())
    }));
    merged
}

/// Replays on `disk` what this process did to the recent repositories: those
/// it opened go to the front in its order, those it removed go.
fn merge_recent(was: &Value, now: &Value, disk: Value) -> Value {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let (was, now, disk) = (list(was), list(now), list(&disk));

    // The tail that is still in the old order was not touched.
    let mut untouched = now.len();
    let mut older = was.len();
    while untouched > 0 {
        match was[..older].iter().rposition(|p| *p == now[untouched - 1]) {
            Some(position) => older = position,
            None => break,
        }
        untouched -= 1;
    }
    let mut merged = now[..untouched].to_vec();
    merged.extend(
        disk.into_iter()
            .filter(|path| now.contains(path) || !was.contains(path)),
    );
    let mut seen = Vec::new();
    merged.retain(|path| {
        let new = !seen.contains(path);
        if new {
            seen.push(path.clone());
        }
        new
    });
    Value::Array(merged)
}

/// Takes the keys older versions wrote out of the file, once what they stood
/// for is held under the current ones. A credential stays until it has moved
/// to the keychain (see `SettingsState::migrate_legacy_secrets`).
fn replace_legacy_keys(disk: &mut Value, settings: &AppSettings) {
    let Some(root) = disk.as_object_mut() else {
        return;
    };
    for key in [
        "show_line_numbers_in_diff",
        "diff_view_mode",
        "diff_wrap_lines",
    ] {
        root.remove(key);
    }
    if let Some(ai) = root.get_mut("ai").and_then(Value::as_object_mut) {
        ai.remove("base_url_override");
        if settings.ai.legacy_api_key.is_none() {
            ai.remove("api_key");
        }
    }
    if let Some(git) = root.get_mut("git").and_then(Value::as_object_mut) {
        git.remove("sign_commits");
        if let Some(key) = git.remove("gpg_key_id") {
            git.entry("signing_key").or_insert(key);
        }
        if settings.git.legacy_https_token.is_none() {
            git.remove("https_token");
        }
        let accounts = git.get_mut("providers").and_then(Value::as_array_mut);
        for account in accounts.into_iter().flatten() {
            let kept = settings.git.providers.iter().any(|provider| {
                provider.legacy_token.is_some() && Some(provider.id.as_str()) == item_id(account)
            });
            if let Some(account) = account.as_object_mut().filter(|_| !kept) {
                account.remove("token");
            }
        }
    }
}

/// Brings the file at `path` up to date with `settings`, and `base` with what
/// was written. A failure is logged and leaves the file as it was.
pub(crate) fn save(path: &Path, settings: &AppSettings, base: &mut Value) {
    if let Err(error) = try_save(path, settings, base) {
        log::error!("Failed to save settings to {}: {error}", path.display());
    }
}

fn try_save(path: &Path, settings: &AppSettings, base: &mut Value) -> std::io::Result<()> {
    let current = to_json(settings)?;
    if let Some(parent) = path.parent() {
        crate::create_private_dir_all(parent)?;
    }
    let _lock = lock_for_update(path);
    let merged = match read_file(path) {
        StoredFile::Settings(disk) => merge_settings(base, &current, disk, settings),
        StoredFile::Missing => current.clone(),
        StoredFile::Corrupt => {
            let backup = set_aside_corrupt_file(path)?;
            log::warn!(
                "Settings file was not valid JSON and was preserved at {}",
                backup.display()
            );
            current.clone()
        }
        StoredFile::Unreadable(error) => return Err(error),
    };
    write_atomically(path, &serde_json::to_string_pretty(&merged)?)?;
    *base = current;
    Ok(())
}

/// How long a save waits for another instance to finish its own.
const LOCK_TIMEOUT: Duration = Duration::from_secs(2);

/// Holds off other instances between reading the file and replacing it, until
/// the returned handle is dropped. `None`, and no protection, when the lock
/// cannot be had: a save matters more than the race it guards against.
fn lock_for_update(path: &Path) -> Option<File> {
    let file = open_lock_file(&path.with_extension("json.lock"))?;
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => {
                log::warn!("Saving settings without a lock: {error}");
                return None;
            }
        }
    }
}

fn open_lock_file(path: &Path) -> Option<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .inspect_err(|error| log::warn!("Could not open {}: {error}", path.display()))
        .ok()
}

/// Whether this is the only instance running, decided once at startup by who
/// holds a lock on a file next to the settings. The system releases it when
/// the process ends, however it ends.
#[derive(Debug)]
pub(crate) struct InstanceLock {
    _held: Option<File>,
    first: bool,
}

impl InstanceLock {
    pub(crate) fn acquire(config_path: &Path) -> Self {
        let parent = config_path.parent().unwrap_or(Path::new("."));
        let _ = crate::create_private_dir_all(parent);
        let Some(file) = open_lock_file(&parent.join("instance.lock")) else {
            return Self::assumed();
        };
        match file.try_lock() {
            Ok(()) => Self {
                _held: Some(file),
                first: true,
            },
            Err(TryLockError::WouldBlock) => Self {
                _held: None,
                first: false,
            },
            Err(TryLockError::Error(_)) => Self::assumed(),
        }
    }

    /// For when the answer cannot be had: one instance is the usual case.
    pub(crate) fn assumed() -> Self {
        Self {
            _held: None,
            first: true,
        }
    }

    pub(crate) fn is_first(&self) -> bool {
        self.first
    }
}

/// The file `path` stands for, so a settings file linked from elsewhere (a
/// dotfiles repository) is written there rather than replaced by a copy.
fn resolve_link(path: &Path) -> PathBuf {
    if let Ok(target) = std::fs::canonicalize(path) {
        return target;
    }
    match std::fs::read_link(path) {
        Ok(target) => path.parent().unwrap_or(Path::new("")).join(target),
        Err(_) => path.to_path_buf(),
    }
}

/// Replaces `path` in one step, so a crash leaves the old file or the new one
/// and never half of either.
fn write_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    let target = resolve_link(path);
    let temporary = target.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = write_synced(&temporary, text)
        .and_then(|()| std::fs::rename(&temporary, &target))
        // A file mounted on its own cannot be replaced, only written to.
        .or_else(|_| crate::write_private_file(&target, text.as_bytes()));
    let _ = std::fs::remove_file(&temporary);
    written
}

fn write_synced(temporary: &Path, text: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(temporary)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()
    }
    #[cfg(not(unix))]
    {
        let mut file = File::create(temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GraphStyle, StoredWorkspace};
    use serde_json::json;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    fn workspace(id: &str, repos: &[&str]) -> StoredWorkspace {
        serde_json::from_value(json!({
            "id": id,
            "name": id,
            "repos": repos,
            "created_at": "2026-01-01T00:00:00Z",
            "last_opened_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap()
    }

    // ── Loading ───────────────────────────────────────────────────

    #[test]
    fn an_unknown_value_leaves_the_other_settings_alone() {
        let (settings, dropped) = parse_settings(&json!({
            "graph_style": "metro",
            "theme": "Nord",
            "recent_repos": ["/a", "/b"],
            "git": {"providers": [{"id": "p", "display_name": "GitHub", "host": "github.com"}]},
        }));
        assert_eq!(settings.graph_style, GraphStyle::default());
        assert_eq!(settings.theme, "Nord");
        assert_eq!(settings.recent_repos, paths(&["/a", "/b"]));
        assert_eq!(settings.git.providers.len(), 1);
        assert_eq!(dropped, ["graph_style"]);
    }

    #[test]
    fn a_wrong_type_inside_a_section_costs_only_that_field() {
        let (settings, dropped) = parse_settings(&json!({
            "font_size": "big",
            "diff": {"wrap_lines": true, "context_lines": 7, "tab_width": "eight"},
            "ai": {"models_by_provider": {"openai": "gpt", "gemini": 3}},
        }));
        assert_eq!(settings.font_size, 14);
        assert!(settings.diff.wrap_lines);
        assert_eq!(settings.diff.tab_width, crate::TabWidth::Eight);
        assert_eq!(settings.ai.models_by_provider["openai"], "gpt");
        let mut dropped = dropped;
        dropped.sort();
        assert_eq!(
            dropped,
            [
                "ai.models_by_provider.gemini",
                "diff.context_lines",
                "font_size"
            ]
        );
    }

    #[test]
    fn one_bad_workspace_does_not_drop_the_rest() {
        let (settings, dropped) = parse_settings(&json!({
            "workspaces": [
                {"id": "a", "name": "A", "repos": ["/a"]},
                {"id": 7, "name": "B", "repos": ["/b"]},
                {"id": "c", "name": "C", "repos": ["/c", 9], "pinned": true},
                {"id": "d", "name": "D", "layout": {"sidebar_width": "wide", "graph_hidden": true}},
            ],
        }));
        let ids: Vec<&str> = settings.workspaces.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["a", "c", "d"]);
        assert_eq!(settings.workspaces[1].repos, paths(&["/c"]));
        assert!(settings.workspaces[1].pinned);
        assert!(settings.workspaces[2].layout.graph_hidden);
        assert_eq!(
            dropped,
            [
                "workspaces[1]",
                "workspaces[2].repos[1]",
                "workspaces[3].layout.sidebar_width"
            ]
        );
    }

    #[test]
    fn both_names_of_a_renamed_key_do_not_fail_the_section() {
        let (settings, _) = parse_settings(&json!({
            "git": {"gpg_key_id": "OLD", "signing_key": "NEW", "skip_commit_hooks": true},
        }));
        assert!(settings.git.skip_commit_hooks);
        assert!(settings.git.signing_key.is_some());
    }

    #[test]
    fn a_file_is_told_apart_by_what_is_wrong_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert!(matches!(read_file(&path), StoredFile::Missing));
        for bad in [&b"{\"theme\": "[..], b"[]", b"", b"{\"theme\": \"\xff\"}"] {
            std::fs::write(&path, bad).unwrap();
            assert!(matches!(read_file(&path), StoredFile::Corrupt));
        }
        std::fs::write(&path, b"\xef\xbb\xbf{}").unwrap();
        assert!(matches!(read_file(&path), StoredFile::Settings(_)));
        // A directory is not NotFound, and nothing may be written over it.
        assert!(matches!(read_file(dir.path()), StoredFile::Unreadable(_)));
    }

    // ── Merging ───────────────────────────────────────────────────

    /// Saves `ours` as a process that started from `base` would, onto `disk`.
    fn merged(base: &AppSettings, ours: &AppSettings, disk: Value) -> Value {
        merge_settings(&to_json(base).unwrap(), &to_json(ours).unwrap(), disk, ours)
    }

    #[test]
    fn a_save_changes_only_what_this_process_changed() {
        let base = AppSettings::default();
        let mut theirs = base.clone();
        theirs.confirm_destructive_operations = false;
        theirs.diff.wrap_lines = true;
        let mut ours = base.clone();
        ours.font_size = 18;
        ours.diff.show_line_numbers = false;

        let saved = merged(&base, &ours, to_json(&theirs).unwrap());
        let (saved, dropped) = parse_settings(&saved);
        assert!(dropped.is_empty());
        assert!(!saved.confirm_destructive_operations);
        assert!(saved.diff.wrap_lines);
        assert_eq!(saved.font_size, 18);
        assert!(!saved.diff.show_line_numbers);
    }

    #[test]
    fn values_this_version_does_not_know_survive_a_save() {
        let disk = json!({
            "version": 9,
            "graph_style": "metro",
            "a_newer_option": {"x": 1},
            "diff": {"minimap": true},
        });
        let (base, _) = parse_settings(&disk);
        let mut ours = base.clone();
        ours.diff.wrap_lines = true;

        let saved = merged(&base, &ours, disk);
        assert_eq!(saved["version"], 9);
        assert_eq!(saved["graph_style"], "metro");
        assert_eq!(saved["a_newer_option"]["x"], 1);
        assert_eq!(saved["diff"]["minimap"], true);
        assert_eq!(saved["diff"]["wrap_lines"], true);

        let mut ours = base.clone();
        ours.graph_style = GraphStyle::Rails;
        assert_eq!(merged(&base, &ours, saved)["graph_style"], "rails");
    }

    #[test]
    fn workspaces_from_two_instances_are_both_kept() {
        let base = AppSettings {
            workspaces: vec![workspace("shared", &["/a"]), workspace("gone", &["/x"])],
            ..AppSettings::default()
        };
        let mut theirs = base.clone();
        theirs.workspaces.push(workspace("theirs", &["/t"]));
        theirs.workspaces[0].pinned = true;
        let mut ours = base.clone();
        ours.workspaces.retain(|w| w.id != "gone");
        ours.workspaces[0].repos = paths(&["/a", "/b"]);
        ours.workspaces.push(workspace("ours", &["/o"]));

        let (saved, _) = parse_settings(&merged(&base, &ours, to_json(&theirs).unwrap()));
        let ids: Vec<&str> = saved.workspaces.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["shared", "ours", "theirs"]);
        assert!(saved.workspaces[0].pinned);
        assert_eq!(saved.workspaces[0].repos, paths(&["/a", "/b"]));
    }

    #[test]
    fn a_workspace_deleted_elsewhere_stays_deleted_unless_changed_here() {
        let base = AppSettings {
            workspaces: vec![workspace("idle", &["/a"]), workspace("in-use", &["/b"])],
            ..AppSettings::default()
        };
        let mut theirs = base.clone();
        theirs.workspaces.clear();
        let mut ours = base.clone();
        ours.workspaces[1].repos.push("/c".into());

        let (saved, _) = parse_settings(&merged(&base, &ours, to_json(&theirs).unwrap()));
        assert_eq!(saved.workspaces.len(), 1);
        assert_eq!(saved.workspaces[0].id, "in-use");
    }

    #[test]
    fn recent_repositories_from_two_instances_are_combined() {
        let with = |recents: &[&str]| AppSettings {
            recent_repos: paths(recents),
            ..AppSettings::default()
        };
        let base = with(&["/a", "/b", "/c"]);
        let theirs = with(&["/theirs", "/a", "/b", "/c"]);
        let recents = |ours: &AppSettings| {
            parse_settings(&merged(&base, ours, to_json(&theirs).unwrap()))
                .0
                .recent_repos
        };
        assert_eq!(
            recents(&with(&["/new", "/a", "/b", "/c"])),
            paths(&["/new", "/theirs", "/a", "/b", "/c"])
        );
        assert_eq!(
            recents(&with(&["/c", "/a", "/b"])),
            paths(&["/c", "/theirs", "/a", "/b"])
        );
        assert_eq!(
            recents(&with(&["/a", "/c"])),
            paths(&["/theirs", "/a", "/c"])
        );
        let mut capped = with(&["/new", "/a"]);
        capped.max_recent_repos = 2;
        assert_eq!(recents(&capped), paths(&["/new", "/theirs"]));
    }

    #[test]
    fn keys_of_older_versions_are_replaced_by_the_current_ones() {
        let disk = json!({
            "diff_wrap_lines": true,
            "ai": {"provider": "openai", "base_url_override": "https://gw"},
            "git": {"sign_commits": true, "gpg_key_id": "ABCD"},
        });
        let (base, _) = parse_settings(&disk);
        let mut ours = base.clone();
        ours.adopt_legacy_diff_settings();
        ours.ai.adopt_legacy_base_url();
        ours.git.adopt_legacy_signing();

        let saved = merged(&base, &ours, disk);
        assert_eq!(
            saved,
            json!({
                "diff": saved["diff"],
                "ai": {"provider": "openai", "endpoints": {"openai": {
                    "base_url": "https://gw", "allow_insecure_http": false,
                }}},
                "git": {"signing_key": "ABCD", "signing_mode": "gpg"},
            })
        );
        assert_eq!(saved["diff"]["wrap_lines"], true);
    }

    #[test]
    fn a_credential_stays_in_the_file_until_it_has_moved() {
        let disk = json!({
            "ai": {"api_key": "ai-secret"},
            "git": {"https_token": "git-secret", "providers": [
                {"id": "moved", "display_name": "", "host": "", "token": "a"},
                {"id": "stuck", "display_name": "", "host": "", "token": "b"},
            ]},
        });
        let (base, _) = parse_settings(&disk);
        let mut ours = base.clone();
        ours.git.providers[0].legacy_token = None;
        ours.git.providers[0].has_token = true;
        ours.git.legacy_https_token = None;

        let saved = merged(&base, &ours, disk);
        assert_eq!(saved["ai"]["api_key"], "ai-secret");
        assert!(saved["git"].get("https_token").is_none());
        assert!(saved["git"]["providers"][0].get("token").is_none());
        assert_eq!(saved["git"]["providers"][1]["token"], "b");
    }

    // ── Writing ───────────────────────────────────────────────────

    #[test]
    fn a_missing_file_is_written_whole_and_a_bad_one_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("settings.json");
        let settings = AppSettings {
            theme: "Nord".into(),
            ..AppSettings::default()
        };
        let mut base = to_json(&settings).unwrap();
        save(&path, &settings, &mut base);
        assert!(matches!(read_file(&path), StoredFile::Settings(v) if v["theme"] == "Nord"));

        std::fs::write(&path, "{ half").unwrap();
        save(&path, &settings, &mut base);
        assert!(matches!(read_file(&path), StoredFile::Settings(v) if v["theme"] == "Nord"));
        let names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let backup = names.iter().find(|name| name.contains(".corrupt-"));
        let backup = path.with_file_name(backup.expect("the bad file is kept"));
        assert_eq!(std::fs::read_to_string(backup).unwrap(), "{ half");
        assert!(!names.iter().any(|name| name.ends_with(".tmp")));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_is_written_where_it_points_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("dotfiles.json");
        std::fs::write(&target, "{}").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        let path = dir.path().join("settings.json");
        std::os::unix::fs::symlink("dotfiles.json", &path).unwrap();

        let mut base = to_json(&AppSettings::default()).unwrap();
        let settings = AppSettings {
            theme: "Nord".into(),
            ..AppSettings::default()
        };
        save(&path, &settings, &mut base);
        assert!(path.is_symlink());
        assert!(matches!(read_file(&target), StoredFile::Settings(v) if v["theme"] == "Nord"));
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn only_one_running_instance_is_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let first = InstanceLock::acquire(&path);
        assert!(first.is_first());
        assert!(!InstanceLock::acquire(&path).is_first());
        drop(first);
        assert!(InstanceLock::acquire(&path).is_first());
    }
}
