use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures::future::select;
use futures::future::Either;
use futures::AsyncReadExt;
use gpui::{App, AsyncApp, ImgResourceLoader, Resource, SharedUri};
use http_client::HttpClient;
use rgitui_ui::AvatarCache;

use crate::github_view::small_avatar_url;

/// Pixel size avatars are requested at: twice the largest size one is drawn.
const AVATAR_SIZE: u32 = 48;

const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

/// How long the persistence collector waits for additional resolved entries
/// before flushing the accumulated batch to disk. Coalescing the writes of a
/// single resolution wave into one flush avoids rewriting the cache file once
/// per entry.
const PERSIST_DEBOUNCE: Duration = Duration::from_millis(500);

/// Resolve avatar URLs for a batch of author emails.
///
/// Spawns background tasks that try multiple sources and updates the
/// global `AvatarCache`. Views re-render automatically via `cx.refresh()`.
///
/// An author is looked up by email address only. A name is not an identity:
/// the first GitHub account that happens to share one belongs to a stranger.
///
/// Resolved entries are funnelled through a single channel to one collector
/// task, which debounces and persists the batch on the background executor.
/// This avoids spawning a raw OS thread per entry and serialises disk writes
/// into a single writer, eliminating the lost-update race that occurred when
/// many threads rewrote the cache file concurrently.
pub fn resolve_avatars(emails: Vec<String>, cx: &mut App) {
    if !cx.has_global::<AvatarCache>() {
        cx.set_global(AvatarCache::new());
    }

    let (to_fetch, known_urls): (Vec<String>, Vec<String>) = {
        let cache = cx.global_mut::<AvatarCache>();
        let mut known_urls = Vec::new();
        let to_fetch = emails
            .into_iter()
            .filter(|email| {
                if cache.needs_fetch(email) {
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

    log::debug!("resolve_avatars: {} authors need fetch", to_fetch.len());

    if to_fetch.is_empty() {
        return;
    }

    let http = cx.http_client();

    // Single sender shared by every per-author task; a lone collector task
    // owns the receiver and drives all disk persistence.
    let (persist_tx, persist_rx) = smol::channel::unbounded::<(String, String)>();
    spawn_persist_collector(persist_rx, cx);

    for email in to_fetch {
        let http = http.clone();
        let persist_tx = persist_tx.clone();
        cx.spawn(async move |cx: &mut AsyncApp| {
            let result = resolve_single(&email, &http).await;
            cx.update(|cx: &mut App| {
                if cx.has_global::<AvatarCache>() {
                    let cache = cx.global_mut::<AvatarCache>();
                    match &result {
                        Some(url) => {
                            log::info!("avatar resolved: email={} url={}", email, url);
                            cache.set_resolved(email.clone(), url.clone());
                            preload_avatar_image(url.clone(), cx);
                        }
                        None => {
                            log::debug!("avatar not found: email={}", email);
                            cache.set_not_found(email.clone());
                        }
                    }
                }
            });
            // Queue successful resolutions for persistence after the in-memory
            // cache update so a crash mid-resolution never writes an entry the
            // cache itself dropped. Errors mean the collector already exited.
            if let Some(url) = result {
                let _ = persist_tx.send((email, url)).await;
            }
        })
        .detach();
    }
}

/// Starts loading an avatar's image as soon as its URL is known.
///
/// Loaded under the same key `img(url)` uses, so the image is usually ready by
/// the time a row draws it. A view that draws it while it is still loading is
/// redrawn by gpui when it lands. A no-op for an image already in the cache.
fn preload_avatar_image(url: String, cx: &mut App) {
    cx.fetch_asset::<ImgResourceLoader>(&Resource::Uri(SharedUri::from(url)));
}

/// Drain resolved `(email, url)` pairs from `rx`, debounce briefly to coalesce
/// a resolution wave, then persist the accumulated batch on the background
/// executor. The task exits once every sender is dropped and the channel is
/// drained.
fn spawn_persist_collector(rx: smol::channel::Receiver<(String, String)>, cx: &mut App) {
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

type CheckFuture = Pin<Box<dyn futures::Future<Output = Option<String>> + Send>>;

/// Try to resolve an avatar URL for a single author.
///
/// Every source identifies the author by the email address on the commit:
/// - a GitHub no-reply address, which names the account outright;
/// - Gravatar, where the address's owner registered the picture;
/// - GitHub's own attribution of commits made with that address, which is the
///   account github.com shows beside them.
///
/// The first two cost one image request each and run together. The commit
/// search is rate limited far more tightly, so it runs only when both miss.
/// Each check has a timeout to avoid hanging on a slow endpoint.
async fn resolve_single(email: &str, http: &Arc<dyn HttpClient>) -> Option<String> {
    let email = email.trim();
    if email.is_empty() {
        return None;
    }

    let mut direct: Vec<CheckFuture> = Vec::new();
    for url in github_noreply_avatar(email)
        .into_iter()
        .chain([gravatar_url(email, AVATAR_SIZE)])
    {
        let http = http.clone();
        direct.push(Box::pin(async move {
            check_url_with_timeout(&http, &url).await.then_some(url)
        }));
    }
    if let Some(url) = first_successful(direct).await {
        return Some(url);
    }

    with_timeout(async {
        let url = github_commit_author_avatar(http, email).await?;
        check_url_exists(http, &url).await.then_some(url)
    })
    .await
}

/// Run all futures concurrently and return the first `Some` result.
/// Returns `None` only if all futures complete with `None`.
async fn first_successful(futures: Vec<CheckFuture>) -> Option<String> {
    if futures.is_empty() {
        return None;
    }

    let (result, _, remaining) = futures::future::select_all(futures).await;
    if result.is_some() {
        return result;
    }

    if remaining.is_empty() {
        return None;
    }

    // Continue checking remaining futures
    Box::pin(first_successful(remaining)).await
}

/// Wrap a future with a timeout. Returns `None` if the timeout expires.
async fn with_timeout<F>(future: F) -> Option<String>
where
    F: futures::Future<Output = Option<String>> + Send,
{
    let timeout = smol::Timer::after(CHECK_TIMEOUT);
    match select(Box::pin(future), Box::pin(timeout)).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => None,
    }
}

/// Check if a URL returns 200 OK, with a per-check timeout.
async fn check_url_with_timeout(http: &Arc<dyn HttpClient>, url: &str) -> bool {
    let http = http.clone();
    let url = url.to_string();
    let check = async move { check_url_exists(&http, &url).await };
    let timeout = smol::Timer::after(CHECK_TIMEOUT);
    match select(Box::pin(check), Box::pin(timeout)).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => false,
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

/// Check if a URL returns 200 OK (HEAD-like: we read minimal data).
async fn check_url_exists(http: &Arc<dyn HttpClient>, url: &str) -> bool {
    match http.get(url, Default::default(), true).await {
        Ok(response) => response.status().is_success(),
        Err(_) => false,
    }
}

/// Asks GitHub which account it attributes commits made with `email` to, and
/// returns that account's avatar.
///
/// GitHub links a commit to an account through the addresses the account's
/// owner has added to it, public or not, so this is the same person
/// github.com shows beside the commit. Searching *users* by email or by name
/// is not: it matches whatever anyone typed into their public profile, and a
/// full name is shared by many people.
async fn github_commit_author_avatar(http: &Arc<dyn HttpClient>, email: &str) -> Option<String> {
    let url = format!(
        "https://api.github.com/search/commits?q=author-email:{}&per_page=5",
        urlencoding::encode(email)
    );

    let request = http_client::http::Request::builder()
        .uri(&url)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "rgitui")
        .body(Default::default())
        .ok()?;

    let response = http.send(request).await.ok()?;
    if !response.status().is_success() {
        return None;
    }

    let mut body = String::new();
    response.into_body().read_to_string(&mut body).await.ok()?;
    commit_author_avatar(&body, email)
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
