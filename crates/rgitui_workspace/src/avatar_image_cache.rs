//! Avatar pictures kept on disk between sessions.
//!
//! gpui caches decoded images in memory only, so without this every avatar
//! was downloaded again on every launch. The cache sits in the HTTP client the
//! app hands gpui: a GET for an avatar is answered from
//! `$CACHE_DIR/rgitui/avatars/` when a copy younger than a week is there, and
//! a download that succeeds is written there on its way through. Views keep
//! drawing avatars by URL and need not know.
//!
//! Only avatar hosts are cached; every other request passes straight through.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::future::BoxFuture;
use futures::AsyncReadExt;
use http_client::http::{HeaderValue, Method, Request, Response};
use http_client::{AsyncBody, HttpClient, Url};

/// A copy older than this is downloaded again.
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The most the cache may hold; the oldest pictures go first beyond it.
const MAX_BYTES: u64 = 32 * 1024 * 1024;

/// Where avatar pictures are kept.
pub(crate) fn avatar_image_dir() -> PathBuf {
    rgitui_settings::cache_dir().join("avatars")
}

/// Whether `uri` is an avatar picture: GitHub's avatar host, Gravatar, or
/// GitHub's `/{user}.png` redirect.
pub(crate) fn is_avatar_url(uri: &str) -> bool {
    let Some(rest) = uri.strip_prefix("https://") else {
        return false;
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let path = path.split(['?', '#']).next().unwrap_or("");
    match host.to_ascii_lowercase().as_str() {
        "avatars.githubusercontent.com" => true,
        "www.gravatar.com" | "gravatar.com" | "secure.gravatar.com" => path.starts_with("avatar/"),
        "github.com" => path.ends_with(".png") && !path.contains('/'),
        _ => false,
    }
}

/// The file a picture is kept in: a hash of its URL.
pub(crate) fn cache_file(dir: &Path, uri: &str) -> PathBuf {
    dir.join(format!("{:x}", md5::compute(uri.as_bytes())))
}

/// A file in the cache, as pruning sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedFile {
    pub path: PathBuf,
    pub bytes: u64,
    pub age: Duration,
}

/// Which files to delete: everything older than a week, then the oldest
/// until what is left fits in `max_bytes`.
pub(crate) fn files_to_prune(mut files: Vec<CachedFile>, max_bytes: u64) -> Vec<PathBuf> {
    files.sort_by_key(|file| std::cmp::Reverse(file.age));
    let mut total: u64 = files.iter().map(|file| file.bytes).sum();
    let mut doomed = Vec::new();
    for file in files {
        if file.age >= MAX_AGE || total > max_bytes {
            total = total.saturating_sub(file.bytes);
            doomed.push(file.path);
        }
    }
    doomed
}

/// Delete expired pictures and keep the cache under its size cap.
pub(crate) fn prune_avatar_images(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let files = entries
        .flatten()
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            metadata.is_file().then(|| CachedFile {
                path: entry.path(),
                bytes: metadata.len(),
                age: metadata
                    .modified()
                    .ok()
                    .and_then(|modified| now.duration_since(modified).ok())
                    .unwrap_or_default(),
            })
        })
        .collect();
    for path in files_to_prune(files, MAX_BYTES) {
        if let Err(error) = std::fs::remove_file(&path) {
            log::debug!("Could not delete {}: {error}", path.display());
        }
    }
}

/// The picture kept for `path`, when it is younger than a week.
fn read_fresh(path: &Path) -> Option<Vec<u8>> {
    let metadata = std::fs::metadata(path).ok()?;
    let age = metadata
        .modified()
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())?;
    if age >= MAX_AGE {
        return None;
    }
    std::fs::read(path).ok().filter(|bytes| !bytes.is_empty())
}

fn write_atomically(path: &Path, bytes: &[u8]) {
    let Some(dir) = path.parent() else {
        return;
    };
    if rgitui_settings::create_private_dir_all(dir).is_err() {
        return;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if rgitui_settings::write_private_file(&tmp, bytes).is_ok()
        && std::fs::rename(&tmp, path).is_err()
    {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The app's HTTP client, with avatar pictures served from and saved to disk.
pub(crate) struct AvatarImageCache {
    inner: Arc<dyn HttpClient>,
    dir: PathBuf,
}

impl AvatarImageCache {
    pub(crate) fn new(inner: Arc<dyn HttpClient>, dir: PathBuf) -> Self {
        Self { inner, dir }
    }
}

impl HttpClient for AvatarImageCache {
    fn user_agent(&self) -> Option<&HeaderValue> {
        self.inner.user_agent()
    }

    fn proxy(&self) -> Option<&Url> {
        self.inner.proxy()
    }

    fn send(
        &self,
        request: Request<AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let uri = request.uri().to_string();
        if *request.method() != Method::GET || !is_avatar_url(&uri) {
            return self.inner.send(request);
        }
        let path = cache_file(&self.dir, &uri);
        let inner = self.inner.clone();
        Box::pin(async move {
            if let Some(bytes) = read_fresh(&path) {
                return Ok(Response::builder()
                    .status(200)
                    .body(AsyncBody::from(bytes))?);
            }
            let response = inner.send(request).await?;
            if !response.status().is_success() {
                return Ok(response);
            }
            let (parts, mut body) = response.into_parts();
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes).await?;
            if !bytes.is_empty() {
                write_atomically(&path, &bytes);
            }
            Ok(Response::from_parts(parts, AsyncBody::from(bytes)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_avatar_hosts_are_cached() {
        for uri in [
            "https://avatars.githubusercontent.com/u/1?v=4&s=48",
            "https://www.gravatar.com/avatar/abc?s=48&d=404",
            "https://github.com/defunkt.png?size=48",
        ] {
            assert!(is_avatar_url(uri), "{uri}");
        }
        for uri in [
            "http://avatars.githubusercontent.com/u/1",
            "https://api.github.com/search/commits?q=x",
            "https://github.com/owner/repo/raw/main/logo.png",
            "https://www.gravatar.com/profile/abc",
            "https://example.com/avatar.png",
        ] {
            assert!(!is_avatar_url(uri), "{uri}");
        }
    }

    #[test]
    fn a_picture_is_kept_under_a_hash_of_its_url() {
        let dir = Path::new("cache");
        let a = cache_file(dir, "https://avatars.githubusercontent.com/u/1");
        let b = cache_file(dir, "https://avatars.githubusercontent.com/u/2");
        assert_ne!(a, b);
        assert_eq!(
            a,
            cache_file(dir, "https://avatars.githubusercontent.com/u/1")
        );
        assert!(!a.to_string_lossy().contains("githubusercontent"));
    }

    fn file(name: &str, bytes: u64, days: u64) -> CachedFile {
        CachedFile {
            path: PathBuf::from(name),
            bytes,
            age: Duration::from_secs(days * 24 * 60 * 60),
        }
    }

    #[test]
    fn pruning_drops_expired_files_then_the_oldest_over_the_cap() {
        let files = vec![
            file("new", 40, 0),
            file("expired", 1, 8),
            file("old", 40, 3),
            file("older", 40, 5),
        ];
        let mut doomed = files_to_prune(files, 100);
        doomed.sort();
        assert_eq!(
            doomed,
            vec![PathBuf::from("expired"), PathBuf::from("older")]
        );
    }

    #[test]
    fn nothing_is_pruned_when_everything_is_fresh_and_fits() {
        assert!(files_to_prune(vec![file("a", 10, 1), file("b", 10, 2)], 100).is_empty());
    }

    #[test]
    fn a_kept_picture_is_read_back_only_while_fresh() {
        let dir = std::env::temp_dir().join(format!("rgitui_avatar_images_{}", std::process::id()));
        let path = cache_file(&dir, "https://avatars.githubusercontent.com/u/9");
        write_atomically(&path, b"png bytes");
        assert_eq!(read_fresh(&path).as_deref(), Some(&b"png bytes"[..]));
        assert_eq!(read_fresh(&dir.join("missing")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
