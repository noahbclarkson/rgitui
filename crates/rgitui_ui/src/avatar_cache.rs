use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gpui::{App, Global};
use rgitui_settings::SettingsState;

static DISK_CACHE_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// A short identifier for an email address that is safe to log: the first
/// character of the local part and the domain, never the full address.
pub fn redact_email(email: &str) -> String {
    let email = email.trim();
    match email.split_once('@') {
        Some((local, domain)) if !local.is_empty() && !domain.is_empty() => {
            let first = local.chars().next().unwrap_or('*');
            format!("{first}***@{domain}")
        }
        _ => "***".to_string(),
    }
}

/// Whether the user lets rgitui fetch avatars. Off when no settings global has
/// been installed yet.
pub fn avatars_enabled(cx: &App) -> bool {
    cx.try_global::<SettingsState>()
        .is_some_and(|state| state.settings().fetch_avatars)
}

/// The picture to draw for `email`, or `None` while avatars are off.
///
/// Views ask here and not the cache itself: the cache file outlives the
/// setting, and drawing a remembered URL downloads the image again.
pub fn shown_avatar_url(email: &str, cx: &App) -> Option<String> {
    if !avatars_enabled(cx) {
        return None;
    }
    cx.try_global::<AvatarCache>()?
        .avatar_url(email)
        .map(str::to_string)
}

/// How long "this address has no picture anywhere" stands before the sources
/// are asked again, in seconds.
pub const NOT_FOUND_RETRY_SECS: u64 = 7 * 24 * 60 * 60;

/// Resolved avatar state for an email address.
#[derive(Clone, Debug, PartialEq)]
pub enum AvatarState {
    /// Successfully resolved to a URL.
    Resolved(String),
    /// Every source answered that there is no picture, at `checked_at`
    /// (seconds since the epoch).
    NotFound { checked_at: u64 },
    /// A source could not be asked — a timeout, a rate limit — so nothing is
    /// known yet. Asked again from `retry_at`.
    Unavailable { retry_at: u64 },
}

/// An entry as the cache file keeps it.
#[derive(Clone, Debug, PartialEq)]
pub enum PersistedAvatar {
    Resolved(String),
    NotFound { checked_at: u64 },
}

impl PersistedAvatar {
    /// The text after `email=`: the URL, or `!` and when it was checked. A URL
    /// never starts with `!`.
    fn encode(&self) -> String {
        match self {
            PersistedAvatar::Resolved(url) => url.clone(),
            PersistedAvatar::NotFound { checked_at } => format!("!{checked_at}"),
        }
    }

    fn decode(value: &str) -> Option<Self> {
        match value.strip_prefix('!') {
            Some(checked_at) => checked_at
                .parse()
                .ok()
                .map(|checked_at| PersistedAvatar::NotFound { checked_at }),
            None => (!value.is_empty()).then(|| PersistedAvatar::Resolved(value.to_string())),
        }
    }
}

/// What the cache file held, ready to load.
#[derive(Debug, Default, PartialEq)]
pub struct AvatarDiskState {
    pub entries: HashMap<String, PersistedAvatar>,
}

/// Global cache mapping email addresses to avatar image URLs.
///
/// Render code reads from this via `cx.try_global::<AvatarCache>()`.
/// Resolution tasks (spawned by the workspace) write to it and notify views.
///
/// Persisted to `$CACHE_DIR/rgitui/avatars.txt`, one line per address:
/// `email=url` for an avatar, `email=!<seconds>` for an address no source has
/// a picture for, which is not asked about again for a week.
pub struct AvatarCache {
    cache: HashMap<String, AvatarState>,
    pending: HashSet<String>,
    order: VecDeque<String>,
    /// The cache file has been read into memory. Until then every address
    /// looks unknown, so lookups wait for it.
    disk_loaded: bool,
    /// Addresses asked about before the cache file was read.
    deferred: Vec<String>,
}

impl Global for AvatarCache {}

impl Default for AvatarCache {
    fn default() -> Self {
        Self::new()
    }
}

impl AvatarCache {
    const MAX_ENTRIES: usize = 2000;

    /// The cache file of versions that also matched an author to a GitHub
    /// account by name, or by an email address typed into a public profile.
    /// Those guesses put strangers' pictures on commits, and nothing in the
    /// file tells a guess from a sound entry, so it is deleted, not read.
    const GUESSED_DISK_CACHE: &'static str = "avatar_cache.txt";

    const DISK_CACHE_FILE: &'static str = "avatars.txt";

    /// Where earlier versions kept the cache: the config directory, under a
    /// second `rgitui`.
    fn legacy_disk_cache_dir() -> PathBuf {
        rgitui_settings::config_dir().join("rgitui")
    }

    fn disk_cache_path() -> PathBuf {
        rgitui_settings::cache_dir().join(Self::DISK_CACHE_FILE)
    }

    /// Read the cache file, first carrying over the one earlier versions kept
    /// in the config directory. Not-found entries older than
    /// [`NOT_FOUND_RETRY_SECS`] are dropped so they are asked about again.
    pub fn load_from_disk(now: u64) -> AvatarDiskState {
        let legacy_dir = Self::legacy_disk_cache_dir();
        remove_if_present(&legacy_dir.join(Self::GUESSED_DISK_CACHE));
        let path = Self::disk_cache_path();
        let legacy = legacy_dir.join(Self::DISK_CACHE_FILE);
        let content = match fs::read_to_string(&legacy) {
            Ok(legacy_content) => Self::migrate(&legacy_content, &path, &legacy),
            Err(_) => fs::read_to_string(&path).unwrap_or_default(),
        };
        Self::disk_state(&content, now)
    }

    /// Merge the legacy file into the current one, write the result, and
    /// remove the legacy file once its entries are safe.
    fn migrate(legacy_content: &str, path: &Path, legacy: &Path) -> String {
        let _guard = DISK_CACHE_WRITE_LOCK.lock();
        let current = fs::read_to_string(path).unwrap_or_default();
        let known = Self::parse_entries(&current);
        let carried: Vec<_> = Self::parse_entries(legacy_content)
            .into_iter()
            .filter(|(email, _)| !known.contains_key(email))
            .collect();
        let merged = Self::merge_entries(&current, &carried);
        if write_atomically(path, &merged) {
            remove_if_present(legacy);
            if let Some(dir) = legacy.parent() {
                // Only succeeds when nothing else lives there.
                let _ = fs::remove_dir(dir);
            }
        }
        merged
    }

    fn disk_state(content: &str, now: u64) -> AvatarDiskState {
        let entries = Self::parse_entries(content)
            .into_iter()
            .filter(|(_, entry)| match entry {
                PersistedAvatar::Resolved(_) => true,
                PersistedAvatar::NotFound { checked_at } => {
                    now.saturating_sub(*checked_at) < NOT_FOUND_RETRY_SECS
                }
            })
            .collect();
        AvatarDiskState { entries }
    }

    /// Parse `email=value` entries from cache file content.
    fn parse_entries(content: &str) -> HashMap<String, PersistedAvatar> {
        content
            .lines()
            .filter_map(|line| {
                let (email, value) = line.trim().split_once('=')?;
                if email.is_empty() {
                    return None;
                }
                Some((email.to_string(), PersistedAvatar::decode(value)?))
            })
            .collect()
    }

    fn merge_entries(content: &str, new_entries: &[(String, PersistedAvatar)]) -> String {
        let mut entries = Self::parse_entries(content);
        for (email, entry) in new_entries {
            entries.insert(email.clone(), entry.clone());
        }
        let mut entries: Vec<_> = entries.into_iter().collect();
        entries.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        entries
            .into_iter()
            .map(|(email, entry)| format!("{email}={}", entry.encode()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Persist a batch with one read/merge/atomic-write cycle. Writers are
    /// serialized so overlapping resolution waves cannot lose entries.
    pub fn save_entries_to_disk(new_entries: &[(String, PersistedAvatar)]) {
        if new_entries.is_empty() {
            return;
        }
        let Ok(_write_guard) = DISK_CACHE_WRITE_LOCK.lock() else {
            return;
        };
        let path = Self::disk_cache_path();
        let existing_content = fs::read_to_string(&path).unwrap_or_default();
        write_atomically(&path, &Self::merge_entries(&existing_content, new_entries));
    }

    pub fn new() -> Self {
        Self {
            cache: HashMap::new(),
            pending: HashSet::new(),
            order: VecDeque::new(),
            disk_loaded: false,
            deferred: Vec::new(),
        }
    }

    /// Whether the cache file has been read in.
    pub fn is_disk_loaded(&self) -> bool {
        self.disk_loaded
    }

    /// Hold addresses asked about before the cache file was read.
    pub fn defer(&mut self, emails: impl IntoIterator<Item = String>) {
        self.deferred.extend(emails);
    }

    /// Take in what the cache file held, without overwriting anything this
    /// session has already learnt, and hand back the addresses that waited.
    pub fn apply_disk_state(&mut self, state: AvatarDiskState) -> Vec<String> {
        for (email, entry) in state.entries {
            if self.cache.contains_key(&email) || self.pending.contains(&email) {
                continue;
            }
            match entry {
                PersistedAvatar::Resolved(url) => self.set_resolved(email, url),
                PersistedAvatar::NotFound { checked_at } => self.set_not_found(email, checked_at),
            }
        }
        self.disk_loaded = true;
        std::mem::take(&mut self.deferred)
    }

    /// Get the cached avatar state for an email, if resolved.
    pub fn get(&self, email: &str) -> Option<&AvatarState> {
        self.cache.get(email)
    }

    /// Check if a fetch is already in flight for this email.
    pub fn is_pending(&self, email: &str) -> bool {
        self.pending.contains(email)
    }

    /// Whether to look `email` up now: never while a lookup is running or
    /// once it is resolved, a week after every source said no, and once the
    /// wait after a lookup that could not finish is over.
    pub fn needs_fetch(&self, email: &str, now: u64) -> bool {
        if self.pending.contains(email) {
            return false;
        }
        match self.cache.get(email) {
            None => true,
            Some(AvatarState::Resolved(_)) => false,
            Some(AvatarState::NotFound { checked_at }) => {
                now.saturating_sub(*checked_at) >= NOT_FOUND_RETRY_SECS
            }
            Some(AvatarState::Unavailable { retry_at }) => now >= *retry_at,
        }
    }

    /// Mark an email as having an in-flight fetch.
    pub fn mark_pending(&mut self, email: &str) {
        self.pending.insert(email.to_string());
    }

    /// Store a resolved avatar URL.
    pub fn set_resolved(&mut self, email: String, url: String) {
        log::debug!(
            "AvatarCache::set_resolved: email={} cache_size={}",
            redact_email(&email),
            self.cache.len()
        );
        self.pending.remove(&email);
        if self.cache.len() >= Self::MAX_ENTRIES {
            log::debug!(
                "AvatarCache: evicting NotFound entries at capacity {}",
                Self::MAX_ENTRIES
            );
            // Evict NotFound entries to make room for resolved ones.
            self.cache
                .retain(|_, v| matches!(v, AvatarState::Resolved(_)));
            self.order.retain(|k| self.cache.contains_key(k));

            while self.cache.len() >= Self::MAX_ENTRIES {
                if let Some(oldest) = self.order.pop_front() {
                    self.cache.remove(&oldest);
                } else {
                    break;
                }
            }
        }
        if let Some(pos) = self.order.iter().position(|k| k == &email) {
            self.order.remove(pos);
        }
        self.order.push_back(email.clone());
        self.cache.insert(email, AvatarState::Resolved(url));
    }

    /// Record that no source has a picture for `email`, as of `checked_at`.
    pub fn set_not_found(&mut self, email: String, checked_at: u64) {
        log::debug!("AvatarCache::set_not_found: email={}", redact_email(&email));
        self.set_unresolved(email, AvatarState::NotFound { checked_at });
    }

    /// Record that `email` could not be looked up for now, and when to try
    /// again. Not persisted: the next session asks afresh.
    pub fn set_unavailable(&mut self, email: String, retry_at: u64) {
        log::debug!(
            "AvatarCache::set_unavailable: email={}",
            redact_email(&email)
        );
        self.set_unresolved(email, AvatarState::Unavailable { retry_at });
    }

    fn set_unresolved(&mut self, email: String, state: AvatarState) {
        self.pending.remove(&email);
        // Don't waste capacity on unresolved entries when the cache is full.
        if self.cache.len() >= Self::MAX_ENTRIES && !self.cache.contains_key(&email) {
            log::debug!(
                "AvatarCache: skipped (at capacity), email={}",
                redact_email(&email)
            );
            return;
        }
        if let Some(pos) = self.order.iter().position(|k| k == &email) {
            self.order.remove(pos);
        }
        self.order.push_back(email.clone());
        self.cache.insert(email, state);
    }

    /// Get the avatar URL for an email if resolved, None otherwise.
    pub fn avatar_url(&self, email: &str) -> Option<&str> {
        match self.cache.get(email)? {
            AvatarState::Resolved(url) => Some(url.as_str()),
            AvatarState::NotFound { .. } | AvatarState::Unavailable { .. } => None,
        }
    }
}

fn remove_if_present(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn!("Could not delete {}: {error}", path.display());
        }
    }
}

/// Write `content` to `path` through a temporary file in the same directory,
/// so a reader never sees half a file. Returns whether it landed.
fn write_atomically(path: &Path, content: &str) -> bool {
    if let Some(parent) = path.parent() {
        if let Err(error) = rgitui_settings::create_private_dir_all(parent) {
            log::warn!("Could not create {}: {error}", parent.display());
            return false;
        }
    }
    let tmp_path = path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    if let Err(error) = rgitui_settings::write_private_file(&tmp_path, content.as_bytes()) {
        log::warn!("Could not write {}: {error}", tmp_path.display());
        return false;
    }
    if let Err(error) = fs::rename(&tmp_path, path) {
        log::warn!("Could not replace {}: {error}", path.display());
        remove_if_present(&tmp_path);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test helper: write content to a unique temp file and return its path.
    fn temp_file(content: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp =
            std::env::temp_dir().join(format!("rgitui_avatar_test_{}_{}", std::process::id(), id,));
        std::fs::write(&tmp, content).unwrap();
        tmp
    }

    /// Parse entries from a given path (used to test the parser in isolation
    /// without hitting the real disk cache path).
    fn parse_from_path(path: &std::path::Path) -> HashMap<String, PersistedAvatar> {
        let content = std::fs::read_to_string(path).expect("temp test file should exist");
        AvatarCache::parse_entries(&content)
    }

    fn resolved(url: &str) -> PersistedAvatar {
        PersistedAvatar::Resolved(url.to_string())
    }

    const DAY: u64 = 24 * 60 * 60;

    #[test]
    fn test_parse_entries_single() {
        let path = temp_file("alice@example.com=https://avatars.githubusercontent.com/u/1\n");
        let entries = parse_from_path(&path);
        std::fs::remove_file(&path).ok();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries.get("alice@example.com"),
            Some(&resolved("https://avatars.githubusercontent.com/u/1"))
        );
    }

    #[test]
    fn test_parse_entries_multiple() {
        let path = temp_file(
            "alice@example.com=https://a.com\n\
             bob@example.com=https://b.com\n",
        );
        let entries = parse_from_path(&path);
        std::fs::remove_file(&path).ok();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries.get("alice@example.com"),
            Some(&resolved("https://a.com"))
        );
        assert_eq!(
            entries.get("bob@example.com"),
            Some(&resolved("https://b.com"))
        );
    }

    #[test]
    fn a_not_found_entry_keeps_when_it_was_checked() {
        let entries =
            AvatarCache::parse_entries("ghost@example.com=!1700000000\nbad@example.com=!x");
        assert_eq!(
            entries.get("ghost@example.com"),
            Some(&PersistedAvatar::NotFound {
                checked_at: 1_700_000_000
            })
        );
        assert!(!entries.contains_key("bad@example.com"));
    }

    #[test]
    fn a_week_old_not_found_entry_is_dropped_on_load() {
        let now = 100 * DAY;
        let content = format!(
            "fresh@example.com=!{}\nstale@example.com=!{}\nalice@example.com=https://a.com",
            now - DAY,
            now - 8 * DAY
        );
        let state = AvatarCache::disk_state(&content, now);
        assert!(state.entries.contains_key("fresh@example.com"));
        assert!(!state.entries.contains_key("stale@example.com"));
        assert!(state.entries.contains_key("alice@example.com"));
    }

    #[test]
    fn test_parse_entries_empty_file() {
        let path = temp_file("");
        let entries = parse_from_path(&path);
        std::fs::remove_file(&path).ok();
        assert!(entries.is_empty());
    }

    #[test]
    fn test_parse_entries_skips_empty_lines() {
        let path =
            temp_file("alice@example.com=https://a.com\n\n  \nbob@example.com=https://b.com\n");
        let entries = parse_from_path(&path);
        std::fs::remove_file(&path).ok();
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn test_parse_entries_skips_lines_without_equals() {
        let path = temp_file("not-valid\nalice@example.com=https://a.com\nalso-invalid\n");
        let entries = parse_from_path(&path);
        std::fs::remove_file(&path).ok();
        assert_eq!(entries.len(), 1);
        assert!(entries.contains_key("alice@example.com"));
    }

    #[test]
    fn test_parse_entries_skips_empty_email_or_url() {
        let path =
            temp_file("=https://a.com\nalice@example.com=\nvalid@example.com=https://b.com\n");
        let entries = parse_from_path(&path);
        std::fs::remove_file(&path).ok();
        assert_eq!(entries.len(), 1);
        assert!(entries.contains_key("valid@example.com"));
    }

    #[test]
    fn test_merge_entries_batches_and_overwrites_deterministically() {
        let merged = AvatarCache::merge_entries(
            "bob@example.com=https://old.example/bob",
            &[
                (
                    "alice@example.com".into(),
                    resolved("https://example/alice"),
                ),
                ("bob@example.com".into(), resolved("https://example/bob")),
                (
                    "carol@example.com".into(),
                    PersistedAvatar::NotFound { checked_at: 42 },
                ),
            ],
        );
        assert_eq!(
            merged,
            concat!(
                "alice@example.com=https://example/alice\n",
                "bob@example.com=https://example/bob\n",
                "carol@example.com=!42"
            )
        );
    }

    #[test]
    fn a_redacted_email_hides_the_full_address() {
        let redacted = redact_email("alice@example.com");
        assert_eq!(redacted, "a***@example.com");
        assert!(!redacted.contains("alice"));
        assert_eq!(redact_email("not-an-address"), "***");
        assert_eq!(redact_email("@example.com"), "***");
    }

    // --- AvatarCache in-memory behaviour tests ---

    #[test]
    fn test_cache_set_and_get_resolved() {
        let mut cache = AvatarCache::new();
        cache.set_resolved("alice@example.com".to_string(), "https://a.com".to_string());
        assert_eq!(cache.avatar_url("alice@example.com"), Some("https://a.com"));
        assert_eq!(cache.avatar_url("unknown@example.com"), None);
    }

    #[test]
    fn test_needs_fetch_false_for_resolved() {
        let mut cache = AvatarCache::new();
        cache.set_resolved("alice@example.com".to_string(), "https://a.com".to_string());
        assert!(!cache.needs_fetch("alice@example.com", 0));
    }

    #[test]
    fn a_not_found_address_is_asked_about_again_after_a_week() {
        let mut cache = AvatarCache::new();
        let checked_at = 10 * DAY;
        cache.set_not_found("alice@example.com".to_string(), checked_at);
        assert!(!cache.needs_fetch("alice@example.com", checked_at));
        assert!(!cache.needs_fetch("alice@example.com", checked_at + 6 * DAY));
        assert!(cache.needs_fetch("alice@example.com", checked_at + 7 * DAY));
        assert_eq!(cache.avatar_url("alice@example.com"), None);
    }

    #[test]
    fn an_unfinished_lookup_is_retried_once_its_wait_is_over() {
        let mut cache = AvatarCache::new();
        cache.set_unavailable("alice@example.com".to_string(), 600);
        assert!(!cache.needs_fetch("alice@example.com", 599));
        assert!(cache.needs_fetch("alice@example.com", 600));
    }

    #[test]
    fn test_pending_blocks_fetch() {
        let mut cache = AvatarCache::new();
        cache.mark_pending("alice@example.com");
        assert!(!cache.needs_fetch("alice@example.com", 0));
        assert!(cache.is_pending("alice@example.com"));
    }

    #[test]
    fn lookups_wait_for_the_cache_file_and_then_resume() {
        let mut cache = AvatarCache::new();
        assert!(!cache.is_disk_loaded());
        cache.defer([
            "alice@example.com".to_string(),
            "bob@example.com".to_string(),
        ]);
        let mut entries = HashMap::new();
        entries.insert("alice@example.com".to_string(), resolved("https://a.com"));
        entries.insert(
            "ghost@example.com".to_string(),
            PersistedAvatar::NotFound { checked_at: 5 },
        );
        let waiting = cache.apply_disk_state(AvatarDiskState { entries });
        assert!(cache.is_disk_loaded());
        assert_eq!(waiting, vec!["alice@example.com", "bob@example.com"]);
        assert_eq!(cache.avatar_url("alice@example.com"), Some("https://a.com"));
        assert!(!cache.needs_fetch("ghost@example.com", 6));
    }

    #[test]
    fn the_cache_file_never_overwrites_what_this_session_learnt() {
        let mut cache = AvatarCache::new();
        cache.set_resolved("alice@example.com".into(), "https://new".into());
        let mut entries = HashMap::new();
        entries.insert("alice@example.com".to_string(), resolved("https://old"));
        cache.apply_disk_state(AvatarDiskState { entries });
        assert_eq!(cache.avatar_url("alice@example.com"), Some("https://new"));
    }

    #[test]
    fn test_resolve_clears_pending() {
        let mut cache = AvatarCache::new();
        cache.mark_pending("alice@example.com");
        assert!(cache.is_pending("alice@example.com"));
        cache.set_resolved("alice@example.com".to_string(), "https://a.com".to_string());
        assert!(!cache.is_pending("alice@example.com"));
        assert_eq!(cache.avatar_url("alice@example.com"), Some("https://a.com"));
    }

    #[test]
    fn test_resolve_overwrites_not_found() {
        let mut cache = AvatarCache::new();
        cache.set_not_found("alice@example.com".to_string(), 0);
        cache.set_resolved("alice@example.com".to_string(), "https://a.com".to_string());
        assert!(!cache.needs_fetch("alice@example.com", NOT_FOUND_RETRY_SECS));
        assert_eq!(cache.avatar_url("alice@example.com"), Some("https://a.com"));
    }

    #[test]
    fn test_lru_eviction() {
        let mut cache = AvatarCache::new();
        // Force it to fill up artificially if we could, but MAX_ENTRIES is 2000.
        // We can just verify the order works for standard insertions.
        cache.set_resolved("1@example.com".to_string(), "url1".to_string());
        cache.set_resolved("2@example.com".to_string(), "url2".to_string());
        assert_eq!(cache.order.len(), 2);
        assert_eq!(cache.order[0], "1@example.com");
        assert_eq!(cache.order[1], "2@example.com");

        // Update 1@example.com should move it to the back
        cache.set_resolved("1@example.com".to_string(), "url1_new".to_string());
        assert_eq!(cache.order.len(), 2);
        assert_eq!(cache.order[0], "2@example.com");
        assert_eq!(cache.order[1], "1@example.com");
    }

    #[cfg(unix)]
    #[test]
    fn written_cache_file_and_new_directory_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rgitui_avatar_mode_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("nested");
        let path = dir.join("avatars.tsv");
        assert!(write_atomically(&path, "a=b\n"));
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The avatar cache's share of the heap census.
///
/// Process-wide rather than per-tab, and reachable from no other crate, so
/// without this walk it is memory the report simply does not see. It is bounded
/// at [`AvatarCache::MAX_ENTRIES`], but each entry is an email and a resolved
/// URL held twice — once in the map, once in the recency queue — which is what
/// the split below makes visible.
#[cfg(feature = "perf")]
mod census {
    use rgitui_perf::{Census, HeapSize};

    use super::{AvatarCache, AvatarState};

    impl HeapSize for AvatarState {
        fn heap_size(&self, census: &mut Census) -> usize {
            match self {
                AvatarState::Resolved(url) => url.heap_size(census),
                AvatarState::NotFound { .. } | AvatarState::Unavailable { .. } => 0,
            }
        }
    }

    impl AvatarCache {
        /// Records the resolved entries, the in-flight set and the recency
        /// queue's second copy of every key.
        pub fn census(&self, census: &mut Census) -> usize {
            census.enter("entries", &self.cache)
                + census.enter("pending", &self.pending)
                + census.enter("recency", &self.order)
        }
    }
}
