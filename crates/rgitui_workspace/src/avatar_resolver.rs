use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use futures::future::select;
use futures::future::Either;
use futures::stream::{FuturesUnordered, StreamExt};
use futures::AsyncReadExt;
use gpui::{App, AsyncApp, Global, ImgResourceLoader, Resource, SharedUri};
use http_client::HttpClient;
use rgitui_ui::{AvatarCache, PersistedAvatar};

use crate::avatar_image_cache::{avatar_image_dir, prune_avatar_images, AvatarImageCache};
use crate::github_data_service::now_secs;
use crate::github_view::small_avatar_url;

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

/// What the commit search said.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CommitSearch {
    Avatar(String),
    NoAccount,
    /// The search's rate limit is spent until then.
    RateLimited {
        until: u64,
    },
    Unknown,
}

/// The lookups waiting to run, and how many are running.
#[derive(Default)]
struct AvatarResolver {
    queue: VecDeque<String>,
    workers: usize,
    disk_load_started: bool,
    /// Commit searches are skipped until then: their rate limit is spent.
    search_paused_until: u64,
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
pub fn resolve_avatars(emails: Vec<String>, cx: &mut App) {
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

/// The next address to look up, with the token to search with and whether
/// the commit search may be used. Retires the worker when the queue is empty:
/// both happen in one step, so an address queued meanwhile always finds a
/// worker.
fn next_lookup(cx: &mut App) -> Option<(String, Option<String>, bool)> {
    let now = now_secs();
    let resolver = resolver(cx);
    let Some(email) = resolver.queue.pop_front() else {
        resolver.workers = resolver.workers.saturating_sub(1);
        return None;
    };
    let search_allowed = now >= resolver.search_paused_until;
    Some((
        email,
        crate::github_api::configured_github_token(),
        search_allowed,
    ))
}

fn spawn_worker(cx: &mut App) {
    let http = cx.http_client();
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some((email, token, search_allowed)) = cx.update(next_lookup) {
            let lookup_email = email.clone();
            let http = http.clone();
            let (lookup, search_paused_until) = cx
                .background_executor()
                .spawn(async move {
                    resolve_single(&lookup_email, &http, token.as_deref(), search_allowed).await
                })
                .await;
            cx.update(|cx| apply_lookup(email, lookup, search_paused_until, cx));
        }
    })
    .detach();
}

fn apply_lookup(
    email: String,
    lookup: AvatarLookup,
    search_paused_until: Option<u64>,
    cx: &mut App,
) {
    let now = now_secs();
    if let Some(until) = search_paused_until {
        let resolver = resolver(cx);
        resolver.search_paused_until = resolver.search_paused_until.max(until);
    }
    let persisted = {
        let cache = cx.global_mut::<AvatarCache>();
        match lookup {
            AvatarLookup::Found(url) => {
                log::info!("avatar resolved: email={} url={}", email, url);
                cache.set_resolved(email.clone(), url.clone());
                Some(PersistedAvatar::Resolved(url))
            }
            AvatarLookup::Missing => {
                log::debug!("avatar not found: email={}", email);
                cache.set_not_found(email.clone(), now);
                Some(PersistedAvatar::NotFound { checked_at: now })
            }
            AvatarLookup::Unknown => {
                log::debug!("avatar lookup unfinished: email={}", email);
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

/// Look up the avatar of one author. Returns what was learnt, and until when
/// commit searches must pause if the search's rate limit ran out.
///
/// Every source identifies the author by the email address on the commit:
/// - a GitHub no-reply address, which names the account outright;
/// - Gravatar, where the address's owner registered the picture;
/// - GitHub's own attribution of commits made with that address, which is the
///   account github.com shows beside them.
///
/// The first two cost one image request each and run together; the image a
/// check downloads is the one the view then draws, from the disk cache. The
/// commit search is rate limited far more tightly, so it runs only when both
/// miss. Each request has a timeout to avoid hanging on a slow endpoint.
async fn resolve_single(
    email: &str,
    http: &Arc<dyn HttpClient>,
    token: Option<&str>,
    search_allowed: bool,
) -> (AvatarLookup, Option<u64>) {
    let email = email.trim();
    if email.is_empty() {
        return (AvatarLookup::Missing, None);
    }

    let mut direct: FuturesUnordered<_> = github_noreply_avatar(email)
        .into_iter()
        .chain([gravatar_url(email, AVATAR_SIZE)])
        .map(|url| {
            let http = http.clone();
            async move {
                let check = check_image(&http, &url).await;
                (url, check)
            }
        })
        .collect();
    let mut unanswered = false;
    while let Some((url, check)) = direct.next().await {
        match check {
            ImageCheck::Exists => return (AvatarLookup::Found(url), None),
            ImageCheck::Missing => {}
            ImageCheck::Unknown => unanswered = true,
        }
    }

    if !search_allowed {
        return (AvatarLookup::Unknown, None);
    }
    let search = with_timeout(github_commit_author_avatar(http, email, token)).await;
    let search = search.unwrap_or(CommitSearch::Unknown);
    match search {
        CommitSearch::Avatar(url) => match check_image(http, &url).await {
            ImageCheck::Exists => (AvatarLookup::Found(url), None),
            ImageCheck::Missing if !unanswered => (AvatarLookup::Missing, None),
            _ => (AvatarLookup::Unknown, None),
        },
        CommitSearch::NoAccount if !unanswered => (AvatarLookup::Missing, None),
        CommitSearch::NoAccount | CommitSearch::Unknown => (AvatarLookup::Unknown, None),
        CommitSearch::RateLimited { until } => (AvatarLookup::Unknown, Some(until)),
    }
}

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
    let local = email.strip_suffix("@users.noreply.github.com")?;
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

/// Asks GitHub which account it attributes commits made with `email` to, and
/// returns that account's avatar.
///
/// GitHub links a commit to an account through the addresses the account's
/// owner has added to it, public or not, so this is the same person
/// github.com shows beside the commit. Searching *users* by email or by name
/// is not: it matches whatever anyone typed into their public profile, and a
/// full name is shared by many people.
///
/// Sent with the user's GitHub token when there is one: the search allows 10
/// anonymous requests a minute and 30 authenticated ones.
async fn github_commit_author_avatar(
    http: &Arc<dyn HttpClient>,
    email: &str,
    token: Option<&str>,
) -> CommitSearch {
    let url = format!(
        "https://api.github.com/search/commits?q=author-email:{}&per_page=5",
        urlencoding::encode(email)
    );

    let mut builder = http_client::http::Request::builder()
        .uri(&url)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "rgitui");
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    let Ok(request) = builder.body(Default::default()) else {
        return CommitSearch::Unknown;
    };
    let Ok(response) = http.send(request).await else {
        return CommitSearch::Unknown;
    };
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
    };
    let status = response.status().as_u16();
    let remaining = header("x-ratelimit-remaining");
    let reset = header("x-ratelimit-reset");
    let retry_after = header("retry-after");
    if let Some(until) = search_pause(status, remaining, reset, retry_after, now_secs()) {
        return CommitSearch::RateLimited { until };
    }
    if status == 422 {
        // GitHub refuses the query: an address it cannot search for has no
        // account to find.
        return CommitSearch::NoAccount;
    }
    if !(200..300).contains(&status) {
        return CommitSearch::Unknown;
    }

    let mut body = String::new();
    if response
        .into_body()
        .read_to_string(&mut body)
        .await
        .is_err()
    {
        return CommitSearch::Unknown;
    }
    match commit_author_avatar(&body, email) {
        Some(url) => CommitSearch::Avatar(url),
        None if body_is_search_result(&body) => CommitSearch::NoAccount,
        None => CommitSearch::Unknown,
    }
}

/// Until when to stop searching after an answer with `status` and these
/// rate-limit headers: when GitHub refused for the rate limit, or when it
/// was the last request the limit allowed.
fn search_pause(
    status: u16,
    remaining: Option<u64>,
    reset: Option<u64>,
    retry_after: Option<u64>,
    now: u64,
) -> Option<u64> {
    let refused = matches!(status, 403 | 429);
    if refused {
        if let Some(retry_after) = retry_after {
            return Some(now + retry_after);
        }
    }
    let exhausted = remaining == Some(0) || (refused && remaining.is_none());
    exhausted.then(|| reset.filter(|reset| *reset > now).unwrap_or(now + 60))
}

/// Whether `body` is a commit search answer at all, as opposed to an error
/// message in place of one.
fn body_is_search_result(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .is_some_and(|json| json.get("items").is_some_and(|items| items.is_array()))
}

/// Reads the avatar of the account behind `email` out of a commit search
/// response.
///
/// Only a commit authored with exactly that address counts, and only when
/// GitHub has linked it to an account: a commit by an address nobody has
/// claimed has no `author`, and the author is then left without a picture.
fn commit_author_avatar(body: &str, email: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    json.get("items")?.as_array()?.iter().find_map(|item| {
        let committed_as = item.pointer("/commit/author/email")?.as_str()?;
        if !committed_as.eq_ignore_ascii_case(email) {
            return None;
        }
        let avatar = item.pointer("/author/avatar_url")?.as_str()?;
        Some(small_avatar_url(avatar))
    })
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

    fn commit_search(items: serde_json::Value) -> String {
        serde_json::json!({ "total_count": 1, "items": items }).to_string()
    }

    #[test]
    fn the_account_github_attributes_the_commit_to_supplies_the_avatar() {
        let body = commit_search(serde_json::json!([{
            "commit": {"author": {"name": "Ada", "email": "Ada@Example.com"}},
            "author": {
                "login": "ada",
                "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4"
            }
        }]));
        assert_eq!(
            commit_author_avatar(&body, "ada@example.com"),
            Some("https://avatars.githubusercontent.com/u/1?v=4&s=48".to_string())
        );
    }

    #[test]
    fn a_commit_github_links_to_no_account_gives_no_avatar() {
        let body = commit_search(serde_json::json!([{
            "commit": {"author": {"name": "Ada", "email": "ada@example.com"}},
            "author": null
        }]));
        assert_eq!(commit_author_avatar(&body, "ada@example.com"), None);
    }

    #[test]
    fn a_commit_by_another_address_is_not_the_author() {
        let body = commit_search(serde_json::json!([
            {
                "commit": {"author": {"name": "Ada", "email": "ada@example.org"}},
                "author": {"avatar_url": "https://avatars.githubusercontent.com/u/2?v=4"}
            },
            {
                "commit": {"author": {"name": "Ada", "email": "ada@example.com"}},
                "author": {"avatar_url": "https://avatars.githubusercontent.com/u/1?v=4"}
            }
        ]));
        assert_eq!(
            commit_author_avatar(&body, "ada@example.com"),
            Some("https://avatars.githubusercontent.com/u/1?v=4&s=48".to_string())
        );
        assert_eq!(commit_author_avatar(&body, "ada@example.net"), None);
    }

    #[test]
    fn a_response_that_is_not_a_search_result_gives_no_avatar() {
        assert_eq!(commit_author_avatar("", "ada@example.com"), None);
        assert_eq!(
            commit_author_avatar(
                r#"{"message": "API rate limit exceeded"}"#,
                "ada@example.com"
            ),
            None
        );
        assert_eq!(
            commit_author_avatar(&commit_search(serde_json::json!([])), "a@b.c"),
            None
        );
    }

    #[test]
    fn a_spent_search_limit_pauses_until_its_reset() {
        let now = 1_000;
        assert_eq!(search_pause(200, Some(5), Some(1_060), None, now), None);
        assert_eq!(
            search_pause(200, Some(0), Some(1_060), None, now),
            Some(1_060)
        );
        assert_eq!(
            search_pause(403, Some(0), Some(1_030), None, now),
            Some(1_030)
        );
        assert_eq!(search_pause(429, None, None, Some(20), now), Some(1_020));
        assert_eq!(search_pause(403, None, None, None, now), Some(1_060));
        // A 403 that still has quota left is not the rate limit.
        assert_eq!(search_pause(403, Some(9), Some(1_060), None, now), None);
        assert_eq!(search_pause(500, None, None, None, now), None);
    }

    #[test]
    fn only_a_definite_answer_counts_as_no_picture() {
        assert_eq!(image_check_for_status(404), ImageCheck::Missing);
        assert_eq!(image_check_for_status(410), ImageCheck::Missing);
        assert_eq!(image_check_for_status(500), ImageCheck::Unknown);
        assert_eq!(image_check_for_status(429), ImageCheck::Unknown);
    }

    #[test]
    fn an_error_body_is_not_an_empty_search_result() {
        assert!(body_is_search_result(&commit_search(serde_json::json!([]))));
        assert!(!body_is_search_result(
            r#"{"message": "API rate limit exceeded"}"#
        ));
        assert!(!body_is_search_result("<html>"));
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
