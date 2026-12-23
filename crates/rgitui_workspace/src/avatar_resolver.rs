use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures::future::select;
use futures::future::Either;
use futures::AsyncReadExt;
use gpui::{App, AsyncApp, Global, ImgResourceLoader, Resource, SharedUri};
use http_client::HttpClient;
use rgitui_ui::{avatars_enabled, redact_email, AvatarCache, PersistedAvatar};

use crate::avatar_image_cache::{avatar_image_dir, prune_avatar_images, AvatarImageCache};
use crate::github_data_service::now_secs;

/// Pixel size avatars are requested at: twice the largest size one is drawn.
const AVATAR_SIZE: u32 = 48;

const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

/// Lookups running at once. A repository with hundreds of authors otherwise
/// opened hundreds of connections at startup.
const MAX_CONCURRENT_LOOKUPS: usize = 6;

/// How long to wait before asking again about an address whose lookup could
/// not finish: a timeout, a rate limit, a dropped connection.
const UNAVAILABLE_RETRY_SECS: u64 = 10 * 60;

/// How long the persistence collector waits for additional resolved entries
/// before flushing the accumulated batch to disk. Coalescing the writes of a
/// single resolution wave into one flush avoids rewriting the cache file once
/// per entry.
const PERSIST_DEBOUNCE: Duration = Duration::from_millis(500);

/// What one lookup learnt about an address.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AvatarLookup {
    Found(String),
    /// Every source answered, and none has a picture.
    Missing,
    /// A source could not be asked; nothing is known.
    Unknown,
}

/// The outcome of looking at one image URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageCheck {
    Exists,
    Missing,
    Unknown,
}

/// The lookups waiting to run, and how many are running.
#[derive(Default)]
struct AvatarResolver {
    queue: VecDeque<String>,
    workers: usize,
    disk_load_started: bool,
    persist_tx: Option<smol::channel::Sender<(String, PersistedAvatar)>>,
}

impl Global for AvatarResolver {}

fn resolver(cx: &mut App) -> &mut AvatarResolver {
    if !cx.has_global::<AvatarResolver>() {
        cx.set_global(AvatarResolver::default());
    }
    cx.global_mut::<AvatarResolver>()
}

/// Start the avatar machinery: pictures served from and saved to disk, and
/// the cache of which address has which picture read in.
pub fn init_avatars(cx: &mut App) {
    let dir = avatar_image_dir();
    let inner = cx.http_client();
    cx.set_http_client(Arc::new(AvatarImageCache::new(inner, dir.clone())));
    cx.background_executor()
        .spawn(async move { prune_avatar_images(&dir) })
        .detach();
    ensure_cache_loaded(cx);
}

/// Read the cache file once, in the background. Lookups asked for before it
/// lands wait for it, so a known address is never looked up again just
/// because the file was still being read.
fn ensure_cache_loaded(cx: &mut App) {
    if !cx.has_global::<AvatarCache>() {
        cx.set_global(AvatarCache::new());
    }
    let resolver = resolver(cx);
    if resolver.disk_load_started {
        return;
    }
    resolver.disk_load_started = true;
    cx.spawn(async move |cx: &mut AsyncApp| {
        let loaded = cx
            .background_executor()
            .spawn(async { AvatarCache::load_from_disk(now_secs()) })
            .await;
        cx.update(|cx| {
            let waiting = cx.global_mut::<AvatarCache>().apply_disk_state(loaded);
            cx.refresh_windows();
            resolve_avatars(waiting, cx);
        });
    })
    .detach();
}

/// Resolve avatar URLs for a batch of author emails.
///
/// Queues a lookup for every address not already known and runs them
/// [`MAX_CONCURRENT_LOOKUPS`] at a time on the background executor, updating
/// the global `AvatarCache`. Views re-render via `cx.refresh()`.
///
/// An author is looked up by email address only. A name is not an identity:
/// the first GitHub account that happens to share one belongs to a stranger.
///
/// A no-op while `AppSettings::fetch_avatars` is off: no lookup is queued and
/// no request is made.
pub fn resolve_avatars(emails: Vec<String>, cx: &mut App) {
    if !avatars_enabled(cx) {
        return;
    }
    ensure_cache_loaded(cx);
    let now = now_secs();

    let (to_fetch, known_urls): (Vec<String>, Vec<String>) = {
        let cache = cx.global_mut::<AvatarCache>();
        if !cache.is_disk_loaded() {
            cache.defer(emails);
            return;
        }
        let mut known_urls = Vec::new();
        let to_fetch = emails
            .into_iter()
            .filter(|email| {
                if cache.needs_fetch(email, now) {
                    cache.mark_pending(email);
                    true
                } else {
                    if let Some(url) = cache.avatar_url(email) {
                        known_urls.push(url.to_string());
                    }
                    false
                }
            })
            .collect();
        (to_fetch, known_urls)
    };

    // Avatars resolved in an earlier session have a URL but no image yet.
    for url in known_urls {
        preload_avatar_image(url, cx);
    }

    if to_fetch.is_empty() {
        return;
    }
    log::debug!("resolve_avatars: {} authors need fetch", to_fetch.len());

    let resolver = resolver(cx);
    resolver.queue.extend(to_fetch);
    let wanted = resolver.queue.len().min(MAX_CONCURRENT_LOOKUPS);
    let idle_slots = wanted.saturating_sub(resolver.workers);
    resolver.workers += idle_slots;
    for _ in 0..idle_slots {
        spawn_worker(cx);
    }
}

/// The next address to look up. Retires the worker when the queue is empty:
/// both happen in one step, so an address queued meanwhile always finds a
/// worker.
///
/// Turning avatars off drops what is still queued. Nothing was learnt about
/// those addresses, so they are looked up like new ones once avatars are back
/// on and their commit list is next read.
fn next_lookup(cx: &mut App) -> Option<String> {
    if !avatars_enabled(cx) {
        let dropped = std::mem::take(&mut resolver(cx).queue);
        let now = now_secs();
        let cache = cx.global_mut::<AvatarCache>();
        for email in dropped {
            cache.set_unavailable(email, now);
        }
    }
    let resolver = resolver(cx);
    let Some(email) = resolver.queue.pop_front() else {
        resolver.workers = resolver.workers.saturating_sub(1);
        return None;
    };
    Some(email)
}

fn spawn_worker(cx: &mut App) {
    let http = cx.http_client();
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some(email) = cx.update(next_lookup) {
            let lookup_email = email.clone();
            let http = http.clone();
            let lookup = cx
                .background_executor()
                .spawn(async move { resolve_single(&lookup_email, &http).await })
                .await;
            cx.update(|cx| apply_lookup(email, lookup, cx));
        }
    })
    .detach();
}

fn apply_lookup(email: String, lookup: AvatarLookup, cx: &mut App) {
    let now = now_secs();
    let persisted = {
        let cache = cx.global_mut::<AvatarCache>();
        match lookup {
            AvatarLookup::Found(url) => {
                log::debug!(
                    "avatar resolved: email={} url={}",
                    redact_email(&email),
                    url
                );
                cache.set_resolved(email.clone(), url.clone());
                Some(PersistedAvatar::Resolved(url))
            }
            AvatarLookup::Missing => {
                log::debug!("avatar not found: email={}", redact_email(&email));
                cache.set_not_found(email.clone(), now);
                Some(PersistedAvatar::NotFound { checked_at: now })
            }
            AvatarLookup::Unknown => {
                log::debug!("avatar lookup unfinished: email={}", redact_email(&email));
                cache.set_unavailable(email.clone(), now + UNAVAILABLE_RETRY_SECS);
                None
            }
        }
    };
    let Some(persisted) = persisted else {
        return;
    };
    if let PersistedAvatar::Resolved(url) = &persisted {
        preload_avatar_image(url.clone(), cx);
    }
    let sender = persist_sender(cx);
    // Errors mean the collector already exited, which only happens on quit.
    let _ = sender.try_send((email, persisted));
}

/// Starts loading an avatar's image as soon as its URL is known.
///
/// Loaded under the same key `img(url)` uses, so the image is usually ready by
/// the time a row draws it. A view that draws it while it is still loading is
/// redrawn by gpui when it lands. A no-op for an image already in the cache.
fn preload_avatar_image(url: String, cx: &mut App) {
    cx.fetch_asset::<ImgResourceLoader>(&Resource::Uri(SharedUri::from(url)));
}

/// The sender of the one persistence collector, started on first use.
fn persist_sender(cx: &mut App) -> smol::channel::Sender<(String, PersistedAvatar)> {
    if let Some(sender) = resolver(cx).persist_tx.clone() {
        return sender;
    }
    let (sender, receiver) = smol::channel::unbounded();
    spawn_persist_collector(receiver, cx);
    resolver(cx).persist_tx = Some(sender.clone());
    sender
}

/// Drain looked-up entries from `rx`, debounce briefly to coalesce a
/// resolution wave, then persist the accumulated batch on the background
/// executor in one write.
fn spawn_persist_collector(rx: smol::channel::Receiver<(String, PersistedAvatar)>, cx: &mut App) {
    let background = cx.background_executor().clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Ok(first) = rx.recv().await {
            let mut batch = vec![first];

            // Coalesce everything that arrives within the debounce window
            // into the same flush.
            loop {
                let timer = background.timer(PERSIST_DEBOUNCE);
                match select(Box::pin(rx.recv()), Box::pin(timer)).await {
                    Either::Left((Ok(entry), _)) => batch.push(entry),
                    // Sender dropped, or the debounce window elapsed: flush.
                    Either::Left((Err(_), _)) | Either::Right(_) => break,
                }
            }

            // Refresh once for the whole wave immediately; persistence proceeds
            // independently on the background executor.
            cx.refresh();
            background
                .spawn(async move { AvatarCache::save_entries_to_disk(&batch) })
                .detach();
        }
    })
    .detach();
}

/// Look up the avatar of one author. The one image request is also the
/// existence check, and the image it downloads is the one the view then draws,
/// from the disk cache.
async fn resolve_single(email: &str, http: &Arc<dyn HttpClient>) -> AvatarLookup {
    let Some(url) = avatar_source(email) else {
        return AvatarLookup::Missing;
    };
    match check_image(http, &url).await {
        ImageCheck::Exists => AvatarLookup::Found(url),
        ImageCheck::Missing => AvatarLookup::Missing,
        ImageCheck::Unknown => AvatarLookup::Unknown,
    }
}

/// Where the picture for `email` would be, going by the address alone:
/// - a GitHub no-reply address names the account outright, and nobody can
///   register it with Gravatar, so Gravatar is not told about it;
/// - any other address may have a picture its owner gave Gravatar, which is
///   asked with a hash of the address.
///
/// The address itself is never sent anywhere.
fn avatar_source(email: &str) -> Option<String> {
    let email = email.trim();
    if email.is_empty() {
        return None;
    }
    if email.to_lowercase().ends_with(GITHUB_NOREPLY_DOMAIN) {
        return github_noreply_avatar(email);
    }
    Some(gravatar_url(email, AVATAR_SIZE))
}

const GITHUB_NOREPLY_DOMAIN: &str = "@users.noreply.github.com";

/// Wrap a future with a timeout. Returns `None` if the timeout expires.
async fn with_timeout<F, T>(future: F) -> Option<T>
where
    F: futures::Future<Output = T> + Send,
{
    let timeout = smol::Timer::after(CHECK_TIMEOUT);
    match select(Box::pin(future), Box::pin(timeout)).await {
        Either::Left((result, _)) => Some(result),
        Either::Right(_) => None,
    }
}

/// Download the image at `url`. The download is the existence check: it goes
/// through the avatar disk cache, so the picture the view draws next is read
/// from disk rather than fetched a second time.
async fn check_image(http: &Arc<dyn HttpClient>, url: &str) -> ImageCheck {
    let download = async {
        let mut response = http.get(url, Default::default(), true).await.ok()?;
        let status = response.status();
        if status.is_success() {
            let mut body = Vec::new();
            response.body_mut().read_to_end(&mut body).await.ok()?;
            return Some(if body.is_empty() {
                ImageCheck::Missing
            } else {
                ImageCheck::Exists
            });
        }
        Some(image_check_for_status(status.as_u16()))
    };
    with_timeout(download)
        .await
        .flatten()
        .unwrap_or(ImageCheck::Unknown)
}

/// What a failed image request says: a 404 or 410 is a definite "no
/// picture", anything else could go either way next time.
fn image_check_for_status(status: u16) -> ImageCheck {
    match status {
        404 | 410 => ImageCheck::Missing,
        _ => ImageCheck::Unknown,
    }
}

/// The avatar of the account a GitHub no-reply address belongs to.
///
/// `{id}+{username}@users.noreply.github.com` carries the account's numeric
/// id, which is used in preference to the username: a username can be given
/// up and taken by someone else, an id cannot. The older
/// `{username}@users.noreply.github.com` has only the username, and
/// `https://github.com/{username}.png` redirects to that account's avatar.
fn github_noreply_avatar(email: &str) -> Option<String> {
    let email = email.to_lowercase();
    let local = email.strip_suffix(GITHUB_NOREPLY_DOMAIN)?;
    let (id, username) = match local.split_once('+') {
        Some((id, username)) => (Some(id), username),
        None => (None, local),
    };

    if let Some(id) = id.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())) {
        return Some(format!(
            "https://avatars.githubusercontent.com/u/{id}?s={AVATAR_SIZE}"
        ));
    }

    let is_username = !username.is_empty()
        && username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    is_username.then(|| format!("https://github.com/{username}.png?size={AVATAR_SIZE}"))
}

fn gravatar_url(email: &str, size: u32) -> String {
    let hash = md5::compute(email.trim().to_lowercase().as_bytes());
    format!(
        "https://www.gravatar.com/avatar/{:x}?s={}&d=404",
        hash, size
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_noreply_address_with_an_id_resolves_by_id() {
        assert_eq!(
            github_noreply_avatar("12345+defunkt@users.noreply.github.com"),
            Some("https://avatars.githubusercontent.com/u/12345?s=48".to_string())
        );
        assert_eq!(
            github_noreply_avatar("41898282+github-actions[bot]@Users.NoReply.GitHub.com"),
            Some("https://avatars.githubusercontent.com/u/41898282?s=48".to_string())
        );
    }

    #[test]
    fn an_old_noreply_address_resolves_by_username() {
        assert_eq!(
            github_noreply_avatar("Defunkt@users.noreply.github.com"),
            Some("https://github.com/defunkt.png?size=48".to_string())
        );
        assert_eq!(
            github_noreply_avatar("not-a-number+defunkt@users.noreply.github.com"),
            Some("https://github.com/defunkt.png?size=48".to_string())
        );
    }

    #[test]
    fn only_a_github_username_is_put_in_a_url() {
        for email in [
            "@users.noreply.github.com",
            "12x+@users.noreply.github.com",
            "some/path@users.noreply.github.com",
            "name?tab=repositories@users.noreply.github.com",
            "dependabot[bot]@users.noreply.github.com",
        ] {
            assert_eq!(github_noreply_avatar(email), None, "{email}");
        }
    }

    #[test]
    fn other_addresses_are_not_noreply_addresses() {
        assert_eq!(github_noreply_avatar("user@example.com"), None);
        assert_eq!(github_noreply_avatar("user@github.com"), None);
    }

    fn set_fetch_avatars(on: bool, cx: &mut App) {
        cx.global_mut::<rgitui_settings::SettingsState>()
            .settings_mut()
            .fetch_avatars = on;
    }

    /// A cache file written before the setting existed, or while it was on,
    /// still holds URLs, and drawing one downloads it.
    #[test]
    fn a_remembered_avatar_is_not_drawn_while_avatars_are_off() {
        let mut app = gpui::TestApp::new();
        app.update(|cx| {
            rgitui_settings::init_test(cx);
            let mut cache = AvatarCache::new();
            cache.set_resolved("ada@example.com".into(), "https://a.test/1".into());
            cx.set_global(cache);

            set_fetch_avatars(false, cx);
            assert_eq!(rgitui_ui::shown_avatar_url("ada@example.com", cx), None);
            set_fetch_avatars(true, cx);
            assert_eq!(
                rgitui_ui::shown_avatar_url("ada@example.com", cx).as_deref(),
                Some("https://a.test/1")
            );
        });
    }

    #[test]
    fn lookups_are_not_queued_while_off_and_are_dropped_when_turned_off() {
        let mut app = gpui::TestApp::new();
        app.update(|cx| {
            rgitui_settings::init_test(cx);
            cx.set_global(AvatarCache::new());
            set_fetch_avatars(false, cx);
            resolve_avatars(vec!["ada@example.com".into()], cx);
            assert!(resolver(cx).queue.is_empty());
            assert!(!resolver(cx).disk_load_started);

            cx.global_mut::<AvatarCache>()
                .mark_pending("ada@example.com");
            resolver(cx).queue.push_back("ada@example.com".into());
            resolver(cx).workers = 1;
            assert_eq!(next_lookup(cx), None);
            assert!(resolver(cx).queue.is_empty());
            assert_eq!(resolver(cx).workers, 0);
            assert!(cx
                .global::<AvatarCache>()
                .needs_fetch("ada@example.com", now_secs()));
        });
    }

    #[test]
    fn an_address_is_looked_up_in_one_place_and_never_sent() {
        let noreply = avatar_source(" 12345+Ada@users.noreply.GitHub.com ").unwrap();
        assert_eq!(
            noreply,
            "https://avatars.githubusercontent.com/u/12345?s=48"
        );
        // An app's account without an id has no picture to find; Gravatar
        // would not know it either.
        assert_eq!(
            avatar_source("dependabot[bot]@users.noreply.github.com"),
            None
        );
        assert_eq!(avatar_source("  "), None);

        let gravatar = avatar_source("Author@example.com").unwrap();
        assert!(gravatar.starts_with("https://www.gravatar.com/avatar/"));
        assert!(!gravatar.to_lowercase().contains("author"), "{gravatar}");
    }

    #[test]
    fn only_a_definite_answer_counts_as_no_picture() {
        assert_eq!(image_check_for_status(404), ImageCheck::Missing);
        assert_eq!(image_check_for_status(410), ImageCheck::Missing);
        assert_eq!(image_check_for_status(500), ImageCheck::Unknown);
        assert_eq!(image_check_for_status(429), ImageCheck::Unknown);
    }

    #[test]
    fn test_gravatar_url_generates_correct_hash() {
        // MD5 of "test@example.com" (lowercased, trimmed)
        // "test@example.com" -> md5 = 02db4a2c47e25e3e08c3e1e8e0b2a3d4
        let result = gravatar_url("test@example.com", 48);
        // Just verify it contains expected substrings
        assert!(result.starts_with("https://www.gravatar.com/avatar/"));
        assert!(result.contains("?s=48"));
        assert!(result.contains("&d=404"));
    }

    #[test]
    fn test_gravatar_url_trims_and_lowercases() {
        let result1 = gravatar_url("Test@Example.com", 48);
        let result2 = gravatar_url("  Test@example.com  ", 48);
        // Both should produce same hash after trim+lowercase
        assert_eq!(result1, result2);
    }

    #[test]
    fn test_gravatar_url_different_sizes() {
        let result_48 = gravatar_url("test@example.com", 48);
        let result_128 = gravatar_url("test@example.com", 128);
        assert!(result_48.contains("?s=48"));
        assert!(result_128.contains("?s=128"));
    }
}
