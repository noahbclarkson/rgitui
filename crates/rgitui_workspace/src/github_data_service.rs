//! Every GitHub list the app shows is fetched through here: a memory cache, a
//! disk cache that outlives the session, one request per resource at a time,
//! conditional revalidation, and a pause when the rate limit runs low.
//!
//! A load paints whatever is stored straight away and then, only when the
//! stored copy is older than [`FRESH_FOR_SECS`] or the caller forces it, asks
//! GitHub with the stored ETags whether it changed. An authenticated 304 does
//! not count against the rate limit.

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_channel::{Receiver, Sender};
use futures::StreamExt;
use gpui::{Context, Task};
use http_client::HttpClient;
use rgitui_i18n::{msg, Message};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::github_api::{
    api_resource_for_url, github_get_page, page_url, rate_limit_pause_until, GithubCollectionError,
    GithubRateLimit,
};

const DEFAULT_CACHE_CAPACITY: usize = 128;
const DEFAULT_CACHE_SOURCE_BYTES: usize = 16 * 1024 * 1024;
/// How old a stored copy may be before showing it also asks GitHub whether it
/// changed.
pub(crate) const FRESH_FOR_SECS: u64 = 60;
/// A copy on disk older than this is a miss, and is deleted.
const DISK_MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;
/// Bumped when what a disk entry holds changes shape.
const DISK_SCHEMA: u32 = 1;
const MAX_COLLECTION_PAGES: usize = 10;
/// Pages after the first are fetched this many at a time.
const PAGE_CONCURRENCY: usize = 4;

/// Seconds since the epoch.
pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Whether a load should ask GitHub, given when the stored copy was fetched.
pub(crate) fn needs_revalidation(fetched_at: Option<u64>, now: u64, force: bool) -> bool {
    force || fetched_at.is_none_or(|fetched_at| now.saturating_sub(fetched_at) >= FRESH_FOR_SECS)
}

/// A token's identity in cache keys and file names. Derived with a fixed
/// hash so it is the same in every session; the token itself is never stored.
pub(crate) fn token_fingerprint(token: Option<&str>) -> Option<u64> {
    token.filter(|token| !token.is_empty()).map(|token| {
        let digest = md5::compute(format!("rgitui-github-token\0{token}"));
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&digest.0[..8]);
        u64::from_le_bytes(bytes)
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct GithubDataKey {
    pub owner: String,
    pub repo: String,
    pub resource: String,
    pub auth_fingerprint: Option<u64>,
}

impl GithubDataKey {
    pub fn new(owner: &str, repo: &str, resource: &str, token: Option<&str>) -> Self {
        Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
            resource: resource.to_string(),
            auth_fingerprint: token_fingerprint(token),
        }
    }

    /// The disk cache file for this key: a hash of everything that tells it
    /// apart, so the name gives nothing away and two keys never share a file.
    fn file_name(&self) -> String {
        let auth = self
            .auth_fingerprint
            .map_or_else(|| "anonymous".to_string(), |auth| format!("{auth:016x}"));
        let digest = md5::compute(format!(
            "{}\n{}\n{}\n{}",
            self.owner, self.repo, self.resource, auth
        ));
        format!("{digest:x}.json")
    }
}

/// Anything a list holds: stored in memory, written to disk, read back.
pub(crate) trait GithubRecord:
    Serialize + DeserializeOwned + Clone + Send + Sync + 'static
{
}

impl<T> GithubRecord for T where T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static {}

/// Whether to follow a collection past its first page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pagination {
    /// Every page, up to a bound: the open lists and comment threads.
    All,
    /// The first page only; more on request. The closed and all lists, which
    /// grow without end.
    FirstPage,
}

/// What to load and how to read it.
pub(crate) struct GithubRequest<T> {
    pub owner: String,
    pub repo: String,
    /// The first page's URL; it also names the resource in the cache.
    pub url: String,
    pub token: Option<String>,
    pub pagination: Pagination,
    /// Reads one page's JSON into the fields the panel shows.
    pub parse: fn(&str) -> Result<Vec<T>, String>,
}

impl<T> GithubRequest<T> {
    pub fn key(&self) -> GithubDataKey {
        GithubDataKey::new(&self.owner, &self.repo, &self.url, self.token.as_deref())
    }
}

/// A list as stored, ready to show.
#[derive(Clone, Debug)]
pub(crate) struct GithubSnapshot<T> {
    pub items: Arc<[T]>,
    /// When GitHub last confirmed it, in seconds since the epoch.
    pub fetched_at: u64,
    /// A further page exists that was not fetched.
    pub has_more: bool,
    /// How many of GitHub's pages `items` holds, so the page after them can
    /// be asked for by number.
    pub pages: usize,
}

/// What a load reports, in order: at most one `Cached`, then at most one of
/// the others. A load that finds a fresh copy reports only `Cached`.
pub(crate) enum GithubUpdate<T> {
    /// What was stored, from memory or disk, before any request.
    Cached(GithubSnapshot<T>),
    /// GitHub's answer, now stored.
    Fresh(GithubSnapshot<T>),
    /// No request was made: the rate limit is nearly spent until `until`.
    Paused {
        until: u64,
    },
    Failed(GithubCollectionError),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredPage<T> {
    etag: Option<String>,
    items: Vec<T>,
}

#[derive(Debug)]
struct StoredCollection<T> {
    pages: Vec<StoredPage<T>>,
    has_more: bool,
    fetched_at: u64,
    /// Every page's items in order.
    items: Arc<[T]>,
}

impl<T: Clone> StoredCollection<T> {
    fn new(pages: Vec<StoredPage<T>>, has_more: bool, fetched_at: u64) -> Self {
        let items = pages
            .iter()
            .flat_map(|page| page.items.iter().cloned())
            .collect();
        Self {
            pages,
            has_more,
            fetched_at,
            items,
        }
    }

    fn snapshot(&self) -> GithubSnapshot<T> {
        GithubSnapshot {
            items: self.items.clone(),
            fetched_at: self.fetched_at,
            has_more: self.has_more,
            pages: self.pages.len().max(1),
        }
    }
}

/// A disk cache file. Holds the fields the panels show, never the raw API
/// objects, and nothing about the credentials beyond the hashed file name.
#[derive(Deserialize)]
struct DiskEntry<T> {
    schema: u32,
    owner: String,
    repo: String,
    resource: String,
    fetched_at: u64,
    has_more: bool,
    pages: Vec<StoredPage<T>>,
}

#[derive(Serialize)]
struct DiskEntryRef<'a, T> {
    schema: u32,
    owner: &'a str,
    repo: &'a str,
    resource: &'a str,
    fetched_at: u64,
    has_more: bool,
    pages: &'a [StoredPage<T>],
}

/// Whether a disk entry may be shown for `key`: the current schema, written
/// for this very resource (a file name is a hash, and hashes collide), and
/// younger than a week.
fn disk_entry_is_usable(
    schema: u32,
    owner: &str,
    repo: &str,
    resource: &str,
    fetched_at: u64,
    key: &GithubDataKey,
    now: u64,
) -> bool {
    schema == DISK_SCHEMA
        && owner == key.owner
        && repo == key.repo
        && resource == key.resource
        && now.saturating_sub(fetched_at) < DISK_MAX_AGE_SECS
}

/// Read `key`'s disk entry. A corrupt, foreign or expired file is deleted and
/// reads as a miss. Returns the collection and its size on disk.
fn read_disk_entry<T: GithubRecord>(
    path: &Path,
    key: &GithubDataKey,
    now: u64,
) -> Option<(StoredCollection<T>, usize)> {
    let bytes = std::fs::read(path).ok()?;
    let usable = serde_json::from_slice::<DiskEntry<T>>(&bytes)
        .ok()
        .filter(|entry| {
            disk_entry_is_usable(
                entry.schema,
                &entry.owner,
                &entry.repo,
                &entry.resource,
                entry.fetched_at,
                key,
                now,
            )
        });
    match usable {
        Some(entry) => Some((
            StoredCollection::new(entry.pages, entry.has_more, entry.fetched_at),
            bytes.len(),
        )),
        None => {
            remove_disk_entry(path);
            None
        }
    }
}

fn remove_disk_entry(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn!("Could not delete {}: {error}", path.display());
        }
    }
}

/// Write `bytes` to `path` through a temporary file in the same directory, so
/// a reader never sees half a file.
fn write_atomically(path: &Path, bytes: &[u8]) {
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(error) = rgitui_settings::create_private_dir_all(parent) {
        log::warn!("Could not create {}: {error}", parent.display());
        return;
    }
    let tmp = path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    if let Err(error) = rgitui_settings::write_private_file(&tmp, bytes) {
        log::warn!("Could not write {}: {error}", tmp.display());
        return;
    }
    if let Err(error) = std::fs::rename(&tmp, path) {
        log::warn!("Could not replace {}: {error}", path.display());
        remove_disk_entry(&tmp);
    }
}

/// Delete disk entries nobody has refreshed in a week. Entries still in use
/// are rewritten on every revalidation, so only abandoned ones age out here.
fn prune_disk_cache(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let expired = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age.as_secs() >= DISK_MAX_AGE_SECS);
        if expired {
            remove_disk_entry(&entry.path());
        }
    }
}

fn default_disk_dir() -> PathBuf {
    rgitui_settings::cache_dir().join("github").join("v1")
}

/// One page as it now stands: freshly parsed, or the stored copy when GitHub
/// said it has not changed.
fn resolve_page<T: Clone>(
    body: Option<String>,
    etag: Option<String>,
    previous: Option<&StoredPage<T>>,
    parse: fn(&str) -> Result<Vec<T>, String>,
) -> Result<StoredPage<T>, GithubCollectionError> {
    match body {
        Some(body) => Ok(StoredPage {
            etag,
            items: parse(&body).map_err(|error| {
                log::warn!("GitHub answer could not be read: {error}");
                GithubCollectionError::transport(msg!("github.error.unreadable"))
            })?,
        }),
        None => previous
            .map(|page| StoredPage {
                etag: etag.or_else(|| page.etag.clone()),
                items: page.items.clone(),
            })
            .ok_or_else(|| GithubCollectionError::transport(msg!("github.error.unreadable"))),
    }
}

/// What a revalidation produced.
struct Revalidated<T> {
    collection: StoredCollection<T>,
    /// The collection as its disk entry, serialised off the UI thread.
    serialized: Vec<u8>,
    rate_limit: GithubRateLimit,
}

/// Ask GitHub for `request`, sending the stored ETags. The first page decides
/// how many there are; the rest are fetched [`PAGE_CONCURRENCY`] at a time.
/// Runs on the background executor: network, JSON and serialisation alike.
async fn revalidate<T: GithubRecord>(
    http: Arc<dyn HttpClient>,
    request: GithubRequest<T>,
    previous: Option<Arc<StoredCollection<T>>>,
) -> Result<Revalidated<T>, GithubCollectionError> {
    let GithubRequest {
        owner,
        repo,
        url,
        token,
        pagination,
        parse,
    } = request;
    let token = token.as_deref();
    let previous_page = |index: usize| previous.as_ref().and_then(|stored| stored.pages.get(index));

    let first = github_get_page(
        &http,
        &url,
        token,
        &owner,
        &repo,
        previous_page(0).and_then(|page| page.etag.as_deref()),
    )
    .await?;
    let mut rate_limit = first.rate_limit.clone();
    let first_changed = first.body.is_some();
    // A 304 carries no `Link` header worth trusting, so the shape stays what
    // it was. Nothing can have been added without changing the first page:
    // every list is sorted by most recent update.
    let previous_shape = previous.as_ref().map_or((1, false), |stored| {
        (stored.pages.len().max(1), stored.has_more)
    });
    let first_page = resolve_page(first.body, first.etag, previous_page(0), parse)?;

    let (pages, has_more) = match pagination {
        Pagination::FirstPage => {
            let has_more = if first_changed {
                first.has_next
            } else {
                previous_shape.1
            };
            (vec![first_page], has_more)
        }
        Pagination::All => {
            let total = if first_changed {
                first.last_page.unwrap_or(1).max(1)
            } else {
                previous_shape.0
            };
            let wanted = total.min(MAX_COLLECTION_PAGES);
            if total > wanted {
                log::warn!("GitHub collection {url} has {total} pages; showing the first {wanted}");
            }
            let rest: Vec<_> = futures::stream::iter(2..=wanted)
                .map(|page| {
                    let http = http.clone();
                    let page_url = page_url(&url, page);
                    let etag = previous_page(page - 1).and_then(|page| page.etag.clone());
                    let owner = owner.as_str();
                    let repo = repo.as_str();
                    async move {
                        let response =
                            github_get_page(&http, &page_url, token, owner, repo, etag.as_deref())
                                .await;
                        (page, response)
                    }
                })
                .buffered(PAGE_CONCURRENCY)
                .collect()
                .await;
            let mut pages = Vec::with_capacity(wanted);
            pages.push(first_page);
            for (page, response) in rest {
                let response = response?;
                rate_limit = rate_limit.tighter(response.rate_limit);
                pages.push(resolve_page(
                    response.body,
                    response.etag,
                    previous_page(page - 1),
                    parse,
                )?);
            }
            let has_more = if first_changed {
                total > wanted
            } else {
                previous_shape.1
            };
            (pages, has_more)
        }
    };

    let fetched_at = now_secs();
    let serialized = serde_json::to_vec(&DiskEntryRef {
        schema: DISK_SCHEMA,
        owner: &owner,
        repo: &repo,
        resource: &url,
        fetched_at,
        has_more,
        pages: &pages,
    })
    .map_err(|error| GithubCollectionError::transport(Message::verbatim(error.to_string())))?;
    Ok(Revalidated {
        collection: StoredCollection::new(pages, has_more, fetched_at),
        serialized,
        rate_limit,
    })
}

type ErasedCollection = Arc<dyn Any + Send + Sync>;

fn downcast<T: GithubRecord>(value: ErasedCollection) -> Option<Arc<StoredCollection<T>>> {
    value.downcast::<StoredCollection<T>>().ok()
}

/// What travels to everyone waiting on a resource, before its type is known
/// again on the receiving side.
#[derive(Clone)]
enum FlightEvent {
    Cached(ErasedCollection),
    Fresh(ErasedCollection),
    Paused(u64),
    Failed(GithubCollectionError),
}

/// The updates of one load, in the order [`GithubUpdate`] describes.
pub(crate) struct GithubUpdates<T> {
    receiver: Receiver<FlightEvent>,
    _record: PhantomData<fn() -> T>,
}

impl<T: GithubRecord> GithubUpdates<T> {
    /// The next update, or `None` once the load is over.
    pub async fn next(&self) -> Option<GithubUpdate<T>> {
        loop {
            let update = match self.receiver.recv().await.ok()? {
                FlightEvent::Cached(stored) => {
                    downcast::<T>(stored).map(|stored| GithubUpdate::Cached(stored.snapshot()))
                }
                FlightEvent::Fresh(stored) => {
                    downcast::<T>(stored).map(|stored| GithubUpdate::Fresh(stored.snapshot()))
                }
                FlightEvent::Paused(until) => Some(GithubUpdate::Paused { until }),
                FlightEvent::Failed(error) => Some(GithubUpdate::Failed(error)),
            };
            if let Some(update) = update {
                return Some(update);
            }
        }
    }
}

/// A load in progress: its updates, and whether it will ask GitHub (or read
/// the disk first) rather than only report what memory holds.
pub(crate) struct GithubLoad<T> {
    pub updates: GithubUpdates<T>,
    pub requesting: bool,
}

#[derive(Clone)]
struct CacheEntry {
    value: ErasedCollection,
    bytes: usize,
}

struct GithubMemoryCache {
    entries: HashMap<GithubDataKey, CacheEntry>,
    order: VecDeque<GithubDataKey>,
    capacity: usize,
    max_source_bytes: usize,
    source_bytes: usize,
}

impl GithubMemoryCache {
    fn new(capacity: usize, max_source_bytes: usize) -> Self {
        assert!(capacity > 0);
        assert!(max_source_bytes > 0);
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity,
            max_source_bytes,
            source_bytes: 0,
        }
    }

    fn lookup(&mut self, key: &GithubDataKey) -> Option<CacheEntry> {
        let entry = self.entries.get(key).cloned()?;
        self.touch(key);
        Some(entry)
    }

    fn remove(&mut self, key: &GithubDataKey) {
        if let Some(removed) = self.entries.remove(key) {
            self.source_bytes = self.source_bytes.saturating_sub(removed.bytes);
            self.order.retain(|candidate| candidate != key);
        }
    }

    fn insert(&mut self, key: GithubDataKey, entry: CacheEntry) {
        let entry_bytes = entry.bytes;
        if entry_bytes > self.max_source_bytes {
            log::warn!(
                "GitHub cache entry is too large to retain: {} bytes (budget {})",
                entry_bytes,
                self.max_source_bytes
            );
            self.remove(&key);
            return;
        }

        self.remove(&key);
        while self.entries.len() >= self.capacity
            || self.source_bytes.saturating_add(entry_bytes) > self.max_source_bytes
        {
            if let Some(evicted) = self.order.pop_front() {
                if let Some(evicted) = self.entries.remove(&evicted) {
                    self.source_bytes = self.source_bytes.saturating_sub(evicted.bytes);
                }
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.source_bytes = self.source_bytes.saturating_add(entry_bytes);
        self.entries.insert(key, entry);
    }

    fn touch(&mut self, key: &GithubDataKey) {
        self.order.retain(|candidate| candidate != key);
        self.order.push_back(key.clone());
    }
}

pub(crate) struct GithubDataService {
    cache: GithubMemoryCache,
    in_flight: HashMap<GithubDataKey, Vec<Sender<FlightEvent>>>,
    /// Until when requests to a rate-limit bucket are held back, keyed by
    /// the credentials and the bucket (`core`, `search`).
    pauses: HashMap<(Option<u64>, String), u64>,
    /// Where lists are kept between sessions; `None` keeps them in memory.
    disk_dir: Option<PathBuf>,
    disk_pruned: bool,
}

impl GithubDataService {
    pub fn new() -> Self {
        Self::with_disk_dir(Some(default_disk_dir()))
    }

    fn with_disk_dir(disk_dir: Option<PathBuf>) -> Self {
        Self {
            cache: GithubMemoryCache::new(DEFAULT_CACHE_CAPACITY, DEFAULT_CACHE_SOURCE_BYTES),
            in_flight: HashMap::new(),
            pauses: HashMap::new(),
            disk_dir,
            disk_pruned: false,
        }
    }

    /// Until when requests on these credentials are paused, if they are.
    pub fn paused_until(&self, token: Option<&str>, resource: &str, now: u64) -> Option<u64> {
        self.pauses
            .get(&(token_fingerprint(token), resource.to_string()))
            .copied()
            .filter(|until| *until > now)
    }

    /// Show what is stored for `request`, then revalidate it when it is older
    /// than [`FRESH_FOR_SECS`] or `force` is set. Concurrent loads of one
    /// resource share a single request.
    pub fn load<T: GithubRecord>(
        &mut self,
        request: GithubRequest<T>,
        force: bool,
        http: Arc<dyn HttpClient>,
        cx: &mut Context<Self>,
    ) -> GithubLoad<T> {
        self.prune_disk_once(cx);
        let key = request.key();
        let (sender, receiver) = async_channel::unbounded();
        let updates = GithubUpdates {
            receiver,
            _record: PhantomData,
        };

        let previous = self
            .cache
            .lookup(&key)
            .and_then(|entry| downcast::<T>(entry.value));
        if let Some(previous) = &previous {
            let _ = sender.try_send(FlightEvent::Cached(previous.clone()));
        }
        if !needs_revalidation(
            previous.as_ref().map(|stored| stored.fetched_at),
            now_secs(),
            force,
        ) {
            return GithubLoad {
                updates,
                requesting: false,
            };
        }

        if self.register_waiter(key.clone(), sender) {
            self.start_flight(key, request, previous, force, http, cx);
        }
        GithubLoad {
            updates,
            requesting: true,
        }
    }

    /// What is stored for `request`, from memory or else from disk, without
    /// asking GitHub. For answers that must never cause a request, such as
    /// which pull request a branch has; `None` when nothing is stored.
    pub fn stored<T: GithubRecord>(
        &mut self,
        request: &GithubRequest<T>,
        cx: &mut Context<Self>,
    ) -> Task<Option<GithubSnapshot<T>>> {
        let key = request.key();
        if let Some(stored) = self
            .cache
            .lookup(&key)
            .and_then(|entry| downcast::<T>(entry.value))
        {
            return Task::ready(Some(stored.snapshot()));
        }
        let Some(path) = self.disk_dir.as_ref().map(|dir| dir.join(key.file_name())) else {
            return Task::ready(None);
        };
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let disk_key = key.clone();
            let (stored, bytes) = cx
                .background_executor()
                .spawn(async move { read_disk_entry::<T>(&path, &disk_key, now_secs()) })
                .await?;
            let stored = Arc::new(stored);
            let snapshot = stored.snapshot();
            this.update(cx, |service, _| {
                // A load that finished meanwhile stored something newer.
                if service.cache.lookup(&key).is_none() {
                    service.cache.insert(
                        key,
                        CacheEntry {
                            value: stored,
                            bytes,
                        },
                    );
                }
            })
            .ok();
            Some(snapshot)
        })
    }

    fn prune_disk_once(&mut self, cx: &mut Context<Self>) {
        if self.disk_pruned {
            return;
        }
        self.disk_pruned = true;
        if let Some(dir) = self.disk_dir.clone() {
            cx.background_executor()
                .spawn(async move { prune_disk_cache(&dir) })
                .detach();
        }
    }

    fn start_flight<T: GithubRecord>(
        &mut self,
        key: GithubDataKey,
        request: GithubRequest<T>,
        previous: Option<Arc<StoredCollection<T>>>,
        force: bool,
        http: Arc<dyn HttpClient>,
        cx: &mut Context<Self>,
    ) {
        let disk_path = self.disk_dir.as_ref().map(|dir| dir.join(key.file_name()));
        let resource = api_resource_for_url(&request.url);
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let mut previous = previous;
            if let (None, Some(path)) = (&previous, disk_path.clone()) {
                let disk_key = key.clone();
                let loaded = cx
                    .background_executor()
                    .spawn(async move { read_disk_entry::<T>(&path, &disk_key, now_secs()) })
                    .await;
                if let Some((stored, bytes)) = loaded {
                    let stored = Arc::new(stored);
                    let fetched_at = stored.fetched_at;
                    let entry = CacheEntry {
                        value: stored.clone(),
                        bytes,
                    };
                    let cached_key = key.clone();
                    let event = FlightEvent::Cached(stored.clone());
                    this.update(cx, |service, _| {
                        service.cache.insert(cached_key.clone(), entry);
                        service.broadcast(&cached_key, event);
                    })
                    .ok();
                    previous = Some(stored);
                    if !needs_revalidation(Some(fetched_at), now_secs(), force) {
                        this.update(cx, |service, _| service.finish(&key, None))
                            .ok();
                        return;
                    }
                }
            }

            let paused = this
                .update(cx, |service, _| {
                    service
                        .pauses
                        .get(&(key.auth_fingerprint, resource.to_string()))
                        .copied()
                        .filter(|until| *until > now_secs())
                })
                .ok()
                .flatten();
            if let Some(until) = paused {
                this.update(cx, |service, _| {
                    service.finish(&key, Some(FlightEvent::Paused(until)))
                })
                .ok();
                return;
            }

            let result = cx
                .background_executor()
                .spawn(revalidate(http, request, previous))
                .await;
            this.update(cx, |service, cx| {
                service.complete_flight(key, resource, result, disk_path, cx)
            })
            .ok();
        })
        .detach();
    }

    fn complete_flight<T: GithubRecord>(
        &mut self,
        key: GithubDataKey,
        resource: &str,
        result: Result<Revalidated<T>, GithubCollectionError>,
        disk_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let now = now_secs();
        let event = match result {
            Ok(revalidated) => {
                self.note_rate_limit(&key, resource, &revalidated.rate_limit, now);
                let stored: ErasedCollection = Arc::new(revalidated.collection);
                self.cache.insert(
                    key.clone(),
                    CacheEntry {
                        value: stored.clone(),
                        bytes: revalidated.serialized.len(),
                    },
                );
                if let Some(path) = disk_path {
                    let bytes = revalidated.serialized;
                    cx.background_executor()
                        .spawn(async move { write_atomically(&path, &bytes) })
                        .detach();
                }
                FlightEvent::Fresh(stored)
            }
            Err(error) => {
                let pause = self.note_rate_limit(&key, resource, &error.rate_limit, now);
                if error.invalidates_cache() {
                    self.cache.remove(&key);
                    if let Some(path) = disk_path {
                        cx.background_executor()
                            .spawn(async move { remove_disk_entry(&path) })
                            .detach();
                    }
                }
                match pause {
                    Some(until) if !error.auth_required => FlightEvent::Paused(until),
                    _ => FlightEvent::Failed(error),
                }
            }
        };
        self.finish(&key, Some(event));
    }

    /// Record what GitHub said about the rate limit, and return until when
    /// requests on that bucket now pause, if they do.
    fn note_rate_limit(
        &mut self,
        key: &GithubDataKey,
        resource: &str,
        rate_limit: &GithubRateLimit,
        now: u64,
    ) -> Option<u64> {
        if rate_limit
            .remaining
            .is_some_and(|remaining| remaining <= 10)
        {
            log::warn!(
                "GitHub API quota low for {}/{}: remaining={:?}, reset={:?}",
                key.owner,
                key.repo,
                rate_limit.remaining,
                rate_limit.reset_epoch_seconds
            );
        }
        let bucket = (
            key.auth_fingerprint,
            rate_limit
                .resource
                .clone()
                .unwrap_or_else(|| resource.to_string()),
        );
        let pause = rate_limit_pause_until(rate_limit, now);
        match pause {
            Some(until) => {
                log::info!(
                    "Pausing GitHub {} requests until {until} to stay inside the rate limit",
                    bucket.1
                );
                self.pauses.insert(bucket, until);
            }
            None if rate_limit.remaining.is_some() => {
                self.pauses.remove(&bucket);
            }
            None => {}
        }
        pause
    }

    fn register_waiter(&mut self, key: GithubDataKey, sender: Sender<FlightEvent>) -> bool {
        match self.in_flight.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                entry.get_mut().push(sender);
                false
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(vec![sender]);
                true
            }
        }
    }

    fn broadcast(&self, key: &GithubDataKey, event: FlightEvent) {
        if let Some(waiters) = self.in_flight.get(key) {
            for waiter in waiters {
                let _ = waiter.try_send(event.clone());
            }
        }
    }

    /// End the flight for `key`: send its last event to everyone waiting, and
    /// close their channels.
    fn finish(&mut self, key: &GithubDataKey, event: Option<FlightEvent>) {
        if let Some(event) = event {
            self.broadcast(key, event);
        }
        self.in_flight.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(resource: &str) -> GithubDataKey {
        GithubDataKey::new("owner", "repo", resource, Some("token"))
    }

    fn entry(items: &[u64]) -> CacheEntry {
        let stored = StoredCollection::new(
            vec![StoredPage {
                etag: Some("etag-1".into()),
                items: items.to_vec(),
            }],
            false,
            0,
        );
        CacheEntry {
            value: Arc::new(stored),
            bytes: items.len().max(1),
        }
    }

    fn parse_numbers(body: &str) -> Result<Vec<u64>, String> {
        serde_json::from_str(body).map_err(|error| error.to_string())
    }

    fn snapshot_items(event: FlightEvent) -> Vec<u64> {
        match event {
            FlightEvent::Fresh(stored) => downcast::<u64>(stored).unwrap().items.to_vec(),
            _ => panic!("expected a fresh collection"),
        }
    }

    #[test]
    fn cache_keeps_a_successful_empty_collection() {
        let mut cache = GithubMemoryCache::new(2, 1024);
        let request_key = key("issues-open");
        cache.insert(request_key.clone(), entry(&[]));
        let stored = cache
            .lookup(&request_key)
            .expect("an empty list is a result");
        assert!(downcast::<u64>(stored.value).unwrap().items.is_empty());
    }

    #[test]
    fn a_stored_copy_is_shown_alone_for_a_minute_then_revalidated() {
        let fetched_at = 10_000;
        assert!(!needs_revalidation(Some(fetched_at), fetched_at, false));
        assert!(!needs_revalidation(
            Some(fetched_at),
            fetched_at + 59,
            false
        ));
        assert!(needs_revalidation(Some(fetched_at), fetched_at + 60, false));
        assert!(needs_revalidation(None, fetched_at, false));
        assert!(needs_revalidation(Some(fetched_at), fetched_at, true));
        // A clock that went backwards reads as fresh rather than as ancient.
        assert!(!needs_revalidation(
            Some(fetched_at),
            fetched_at - 500,
            false
        ));
    }

    #[test]
    fn cache_evicts_least_recently_used_entry() {
        let mut cache = GithubMemoryCache::new(2, 1024);
        let first = key("first");
        let second = key("second");
        let third = key("third");
        cache.insert(first.clone(), entry(&[1]));
        cache.insert(second.clone(), entry(&[2]));
        let _ = cache.lookup(&first);
        cache.insert(third, entry(&[3]));

        assert!(cache.entries.contains_key(&first));
        assert!(!cache.entries.contains_key(&second));
    }

    #[test]
    fn cache_evicts_entries_to_stay_within_source_byte_budget() {
        let mut cache = GithubMemoryCache::new(8, 10);
        let first = key("first");
        let second = key("second");
        cache.insert(first.clone(), entry(&[1, 2, 3, 4, 5, 6]));
        cache.insert(second.clone(), entry(&[1, 2, 3, 4, 5, 6]));

        assert!(!cache.entries.contains_key(&first));
        assert!(cache.entries.contains_key(&second));
        assert_eq!(cache.source_bytes, 6);
    }

    #[test]
    fn cache_does_not_retain_single_oversized_entry() {
        let mut cache = GithubMemoryCache::new(8, 5);
        let request_key = key("oversized");
        cache.insert(request_key.clone(), entry(&[1, 2, 3, 4, 5, 6]));

        assert!(!cache.entries.contains_key(&request_key));
        assert_eq!(cache.source_bytes, 0);
    }

    #[test]
    fn removing_an_entry_returns_its_bytes_to_the_budget() {
        let mut cache = GithubMemoryCache::new(8, 100);
        let request_key = key("gone");
        cache.insert(request_key.clone(), entry(&[1, 2, 3]));
        cache.remove(&request_key);
        assert!(cache.lookup(&request_key).is_none());
        assert_eq!(cache.source_bytes, 0);
    }

    #[test]
    fn request_key_partitions_auth_and_resource() {
        let issues = GithubDataKey::new("owner", "repo", "issues", Some("token-a"));
        let prs = GithubDataKey::new("owner", "repo", "prs", Some("token-a"));
        let other_auth = GithubDataKey::new("owner", "repo", "issues", Some("token-b"));
        assert_ne!(issues, prs);
        assert_ne!(issues, other_auth);
    }

    #[test]
    fn token_fingerprints_are_stable_and_treat_empty_as_anonymous() {
        assert_eq!(token_fingerprint(None), None);
        assert_eq!(token_fingerprint(Some("")), None);
        assert_eq!(token_fingerprint(Some("a")), token_fingerprint(Some("a")));
        assert_ne!(token_fingerprint(Some("a")), token_fingerprint(Some("b")));
    }

    #[test]
    fn disk_file_names_never_contain_the_token_and_split_by_auth() {
        let secret = "ghp_secretvalue";
        let signed_in = GithubDataKey::new("owner", "repo", "issues", Some(secret));
        let anonymous = GithubDataKey::new("owner", "repo", "issues", None);
        assert!(!signed_in.file_name().contains(secret));
        assert!(signed_in.file_name().ends_with(".json"));
        assert_ne!(signed_in.file_name(), anonymous.file_name());
        assert_eq!(
            signed_in.file_name(),
            GithubDataKey::new("owner", "repo", "issues", Some(secret)).file_name()
        );
    }

    #[test]
    fn a_disk_entry_is_used_only_for_its_own_resource_and_for_a_week() {
        let request_key = key("issues");
        let now = 1_000_000;
        let usable = |schema, owner: &str, resource: &str, fetched_at| {
            disk_entry_is_usable(
                schema,
                owner,
                "repo",
                resource,
                fetched_at,
                &request_key,
                now,
            )
        };
        assert!(usable(DISK_SCHEMA, "owner", "issues", now - 3600));
        assert!(!usable(
            DISK_SCHEMA,
            "owner",
            "issues",
            now - DISK_MAX_AGE_SECS
        ));
        assert!(!usable(DISK_SCHEMA + 1, "owner", "issues", now));
        assert!(!usable(DISK_SCHEMA, "someone-else", "issues", now));
        assert!(!usable(DISK_SCHEMA, "owner", "pulls", now));
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rgitui_github_cache_{}_{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_disk_entry_round_trips() {
        let dir = scratch_dir("round_trip");
        let request_key = key("issues");
        let path = dir.join(request_key.file_name());
        let pages = vec![StoredPage {
            etag: Some("\"abc\"".into()),
            items: vec![7u64, 8],
        }];
        let bytes = serde_json::to_vec(&DiskEntryRef {
            schema: DISK_SCHEMA,
            owner: "owner",
            repo: "repo",
            resource: "issues",
            fetched_at: 500,
            has_more: true,
            pages: &pages,
        })
        .unwrap();
        write_atomically(&path, &bytes);

        let (stored, size) = read_disk_entry::<u64>(&path, &request_key, 600).expect("usable");
        assert_eq!(&*stored.items, &[7, 8]);
        assert_eq!(stored.pages[0].etag.as_deref(), Some("\"abc\""));
        assert!(stored.has_more);
        assert_eq!(stored.fetched_at, 500);
        assert_eq!(size, bytes.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_or_expired_disk_entry_is_deleted_and_misses() {
        let dir = scratch_dir("corrupt");
        let request_key = key("issues");
        let path = dir.join(request_key.file_name());
        write_atomically(&path, b"{ not json");
        assert!(read_disk_entry::<u64>(&path, &request_key, 600).is_none());
        assert!(!path.exists());

        let pages: Vec<StoredPage<u64>> = Vec::new();
        let bytes = serde_json::to_vec(&DiskEntryRef {
            schema: DISK_SCHEMA,
            owner: "owner",
            repo: "repo",
            resource: "issues",
            fetched_at: 0,
            has_more: false,
            pages: &pages,
        })
        .unwrap();
        write_atomically(&path, &bytes);
        assert!(read_disk_entry::<u64>(&path, &request_key, DISK_MAX_AGE_SECS + 1).is_none());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn singleflight_registers_only_the_first_waiter_as_starter() {
        let mut service = GithubDataService::with_disk_dir(None);
        let (first, _first_rx) = async_channel::unbounded();
        let (second, _second_rx) = async_channel::unbounded();
        let request_key = key("issues");
        assert!(service.register_waiter(request_key.clone(), first));
        assert!(!service.register_waiter(request_key.clone(), second));
        assert_eq!(service.in_flight[&request_key].len(), 2);
    }

    #[test]
    fn singleflight_completion_delivers_one_response_to_all_waiters() {
        let mut service = GithubDataService::with_disk_dir(None);
        let (first, first_rx) = async_channel::unbounded();
        let (second, second_rx) = async_channel::unbounded();
        let request_key = key("issues");
        assert!(service.register_waiter(request_key.clone(), first));
        assert!(!service.register_waiter(request_key.clone(), second));

        let stored: ErasedCollection = entry(&[4, 2]).value;
        service.finish(&request_key, Some(FlightEvent::Fresh(stored)));

        assert_eq!(snapshot_items(first_rx.try_recv().unwrap()), vec![4, 2]);
        assert_eq!(snapshot_items(second_rx.try_recv().unwrap()), vec![4, 2]);
        assert!(first_rx.try_recv().is_err(), "the channel closes after");
        assert!(!service.in_flight.contains_key(&request_key));
    }

    #[test]
    fn not_modified_reuses_the_stored_page_and_keeps_its_etag() {
        let previous = StoredPage {
            etag: Some("etag-1".into()),
            items: vec![1u64, 2, 3],
        };
        let resolved = resolve_page(None, None, Some(&previous), parse_numbers).unwrap();
        assert_eq!(resolved.items, vec![1, 2, 3]);
        assert_eq!(resolved.etag.as_deref(), Some("etag-1"));

        let renewed =
            resolve_page(None, Some("etag-2".into()), Some(&previous), parse_numbers).unwrap();
        assert_eq!(renewed.etag.as_deref(), Some("etag-2"));

        assert!(resolve_page::<u64>(None, None, None, parse_numbers).is_err());
    }

    #[test]
    fn a_changed_page_is_parsed_afresh() {
        let previous = StoredPage {
            etag: Some("etag-1".into()),
            items: vec![1u64],
        };
        let resolved = resolve_page(
            Some("[5, 6]".into()),
            Some("etag-2".into()),
            Some(&previous),
            parse_numbers,
        )
        .unwrap();
        assert_eq!(resolved.items, vec![5, 6]);
        assert_eq!(resolved.etag.as_deref(), Some("etag-2"));
        assert!(resolve_page(Some("oops".into()), None, None, parse_numbers).is_err());
    }

    #[test]
    fn a_low_quota_pauses_its_bucket_and_a_healthy_one_resumes_it() {
        let mut service = GithubDataService::with_disk_dir(None);
        let request_key = key("issues");
        let now = 1_000;
        let low = GithubRateLimit {
            limit: Some(5000),
            remaining: Some(10),
            reset_epoch_seconds: Some(2_000),
            ..Default::default()
        };
        assert_eq!(
            service.note_rate_limit(&request_key, "core", &low, now),
            Some(2_000)
        );
        assert_eq!(
            service.paused_until(Some("token"), "core", now),
            Some(2_000)
        );
        assert_eq!(service.paused_until(Some("token"), "search", now), None);
        assert_eq!(service.paused_until(None, "core", now), None);
        assert_eq!(service.paused_until(Some("token"), "core", 2_000), None);

        let healthy = GithubRateLimit {
            remaining: Some(4000),
            ..low
        };
        assert_eq!(
            service.note_rate_limit(&request_key, "core", &healthy, now),
            None
        );
        assert_eq!(service.paused_until(Some("token"), "core", now), None);
    }

    #[cfg(unix)]
    #[test]
    fn written_cache_file_and_new_directories_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch_dir("modes");
        let dir = root.join("github").join("v1");
        let path = dir.join("entry.json");
        write_atomically(&path, b"{}");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(root.join("github"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
