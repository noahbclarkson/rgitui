use futures::AsyncReadExt;
use http_client::http::StatusCode;
use http_client::HttpClient;
use std::sync::Arc;

/// Error from a GitHub collection fetch. `auth_required` is set for 401/403/404
/// responses — a missing/invalid token on a private repo reads as 404 — so
/// panels can prompt the user to authenticate instead of showing a raw error.
#[derive(Clone, Debug)]
pub(crate) struct GithubCollectionError {
    pub auth_required: bool,
    pub message: String,
    pub rate_limit: GithubRateLimit,
    /// The HTTP status GitHub answered with, or `None` when no answer arrived.
    pub status: Option<u16>,
}

impl GithubCollectionError {
    pub(crate) fn transport(message: String) -> Self {
        Self {
            auth_required: false,
            message,
            rate_limit: GithubRateLimit::default(),
            status: None,
        }
    }

    /// Whether the answer says the stored copy describes something the
    /// current credentials can no longer see: a revoked token or a repository
    /// that is gone or hidden.
    pub(crate) fn invalidates_cache(&self) -> bool {
        matches!(self.status, Some(401 | 404))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GithubRateLimit {
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
    pub reset_epoch_seconds: Option<u64>,
    pub retry_after_seconds: Option<u64>,
    /// The bucket the request counted against: `core`, `search`, ...
    pub resource: Option<String>,
}

impl GithubRateLimit {
    fn is_reported(&self) -> bool {
        self.remaining.is_some()
            || self.reset_epoch_seconds.is_some()
            || self.retry_after_seconds.is_some()
    }

    /// Of two observations of the same bucket, the one that says less quota
    /// is left: pages fetched concurrently arrive in any order.
    pub(crate) fn tighter(self, other: GithubRateLimit) -> GithubRateLimit {
        match (self.is_reported(), other.is_reported()) {
            (false, _) => other,
            (_, false) => self,
            _ if other.remaining.unwrap_or(u64::MAX) < self.remaining.unwrap_or(u64::MAX) => other,
            _ => self,
        }
    }
}

/// Requests left in a bucket below which the app stops asking until the
/// bucket resets, so the user's own tools are not starved by a panel. A tenth
/// of the bucket, at most 50: 50 of an authenticated user's 5,000 an hour,
/// 6 of an anonymous user's 60, 3 of the 30 searches a minute.
pub(crate) fn rate_limit_reserve(limit: Option<u64>) -> u64 {
    limit.map_or(50, |limit| (limit / 10).clamp(1, 50))
}

/// Until when (seconds since the epoch) requests should pause after an
/// answer carrying `rate_limit`, or `None` to carry on.
pub(crate) fn rate_limit_pause_until(rate_limit: &GithubRateLimit, now: u64) -> Option<u64> {
    if let Some(retry_after) = rate_limit.retry_after_seconds {
        return Some(now + retry_after);
    }
    let remaining = rate_limit.remaining?;
    let reset = rate_limit.reset_epoch_seconds?;
    (remaining < rate_limit_reserve(rate_limit.limit) && reset > now).then_some(reset)
}

/// The rate-limit bucket a request to `url` counts against.
pub(crate) fn api_resource_for_url(url: &str) -> &'static str {
    if url.starts_with("https://api.github.com/search/") {
        "search"
    } else {
        "core"
    }
}

/// The token of the first github.com account in the settings that has one.
/// An account saved without a token says nothing about who to be, so it must
/// not stop the search: picking it made every request anonymous.
pub(crate) fn github_token_from(
    providers: &[rgitui_settings::GitProviderRuntime],
) -> Option<String> {
    providers
        .iter()
        .filter(|provider| provider.host.eq_ignore_ascii_case("github.com"))
        .find_map(|provider| provider.token.clone().filter(|token| !token.is_empty()))
}

/// The GitHub token configured in settings, if any.
pub(crate) fn configured_github_token() -> Option<String> {
    github_token_from(&rgitui_settings::current_auth_runtime().git.providers)
}

/// One page of a GitHub REST collection.
#[derive(Debug)]
pub(crate) struct GithubPage {
    /// The page's JSON, or `None` when GitHub answered 304: the copy whose
    /// ETag was sent is still current.
    pub body: Option<String>,
    pub etag: Option<String>,
    pub has_next: bool,
    /// The number of the collection's last page, from the `rel="last"` link.
    pub last_page: Option<usize>,
    pub rate_limit: GithubRateLimit,
}

/// GET one page of a GitHub REST collection, attaching the bearer token only
/// when present so public repositories can be read unauthenticated, and the
/// ETag of the stored copy so an unchanged page costs nothing. Returns a
/// [`GithubCollectionError`] (with `auth_required` flagged for 401/403/404)
/// for anything but 200 and 304.
pub(crate) async fn github_get_page(
    http: &Arc<dyn HttpClient>,
    url: &str,
    token: Option<&str>,
    owner: &str,
    repo: &str,
    etag: Option<&str>,
) -> Result<GithubPage, GithubCollectionError> {
    if !is_supported_github_api_url(url) {
        return Err(GithubCollectionError::transport(format!(
            "Refusing to send GitHub credentials to {url}"
        )));
    }
    let mut builder = http_client::http::Request::builder()
        .uri(url)
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", "rgitui");
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {}", token));
    }
    if let Some(etag) = etag {
        builder = builder.header("If-None-Match", etag);
    }
    let request = builder
        .body(Default::default())
        .map_err(|e: http_client::http::Error| GithubCollectionError::transport(e.to_string()))?;
    let response = http
        .send(request)
        .await
        .map_err(|e| GithubCollectionError::transport(e.to_string()))?;
    let status = response.status();
    let rate_limit = parse_rate_limit(response.headers());
    let response_etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(String::from);
    let link = response
        .headers()
        .get("link")
        .and_then(|value| value.to_str().ok())
        .map(String::from);
    let has_next = link.as_deref().and_then(parse_next_link).is_some();
    let last_page = link.as_deref().and_then(parse_last_page);
    if status == StatusCode::NOT_MODIFIED {
        return Ok(GithubPage {
            body: None,
            etag: response_etag.or_else(|| etag.map(String::from)),
            has_next,
            last_page,
            rate_limit,
        });
    }
    let mut body = String::new();
    response
        .into_body()
        .read_to_string(&mut body)
        .await
        .map_err(|e| GithubCollectionError::transport(e.to_string()))?;
    if !status.is_success() {
        return Err(GithubCollectionError {
            auth_required: github_auth_required(status, &rate_limit),
            message: format_rate_limited_error(
                format_github_collection_error(status, &body, owner, repo),
                &rate_limit,
            ),
            rate_limit,
            status: Some(status.as_u16()),
        });
    }
    Ok(GithubPage {
        body: Some(body),
        etag: response_etag,
        has_next,
        last_page,
        rate_limit,
    })
}

fn github_auth_required(status: StatusCode, rate_limit: &GithubRateLimit) -> bool {
    match status.as_u16() {
        401 | 404 => true,
        403 => rate_limit.remaining != Some(0) && rate_limit.retry_after_seconds.is_none(),
        _ => false,
    }
}

/// `url` asking for page `page` of its collection. The URLs are built from the
/// first page's rather than taken from `Link` headers, so credentials only ever
/// go where the first request went.
pub(crate) fn page_url(url: &str, page: usize) -> String {
    let (base, query) = url.split_once('?').unwrap_or((url, ""));
    let mut params: Vec<&str> = query
        .split('&')
        .filter(|param| !param.is_empty() && !param.starts_with("page="))
        .collect();
    let page_param = format!("page={page}");
    if page > 1 {
        params.push(&page_param);
    }
    if params.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", params.join("&"))
    }
}

fn parse_rate_limit(headers: &http_client::http::HeaderMap) -> GithubRateLimit {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let parse = |name: &str| text(name).and_then(|value| value.parse::<u64>().ok());
    GithubRateLimit {
        limit: parse("x-ratelimit-limit"),
        remaining: parse("x-ratelimit-remaining"),
        reset_epoch_seconds: parse("x-ratelimit-reset"),
        retry_after_seconds: parse("retry-after"),
        resource: text("x-ratelimit-resource").map(String::from),
    }
}

fn format_rate_limited_error(message: String, rate_limit: &GithubRateLimit) -> String {
    if rate_limit.remaining == Some(0) {
        if let Some(reset) = rate_limit.reset_epoch_seconds {
            return format!("{message}. GitHub rate limit resets at Unix timestamp {reset}");
        }
        return format!("{message}. GitHub API rate limit exhausted");
    }
    if let Some(retry_after) = rate_limit.retry_after_seconds {
        return format!("{message}. Retry after {retry_after} seconds");
    }
    message
}

fn is_supported_github_api_url(url: &str) -> bool {
    url.starts_with("https://api.github.com/")
}

/// The URL a `Link` header gives for relation `rel`.
fn parse_link(value: &str, rel: &str) -> Option<String> {
    let wanted = format!(r#"rel="{rel}""#);
    value.split(',').find_map(|part| {
        let mut segments = part.trim().split(';');
        let url = segments
            .next()?
            .trim()
            .strip_prefix('<')?
            .strip_suffix('>')?;
        let matches = segments.any(|segment| segment.trim() == wanted);
        matches.then(|| url.to_string())
    })
}

fn parse_next_link(value: &str) -> Option<String> {
    parse_link(value, "next")
}

/// The page number the `rel="last"` link points at.
fn parse_last_page(value: &str) -> Option<usize> {
    let url = parse_link(value, "last")?;
    let (_, query) = url.split_once('?')?;
    query
        .split('&')
        .find_map(|param| param.strip_prefix("page="))
        .and_then(|page| page.parse().ok())
}

fn github_error_detail(body: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(String::from))
}

/// Recognise GitHub's verbose 403 messages for org-level access restrictions and
/// rewrite them into a short, actionable instruction. Returns `None` if the message
/// does not match a known pattern.
fn rewrite_org_restriction(msg: &str, owner: Option<&str>) -> Option<String> {
    let org_label = owner
        .map(|o| format!("'{}'", o))
        .unwrap_or_else(|| "this".into());

    if msg.contains("OAuth App access restrictions") {
        return Some(format!(
            "The {} org restricts third-party app access. Ask an admin to approve this PAT in org Settings -> Third-party Access -> Personal access tokens, or use a fine-grained PAT approved by the org.",
            org_label
        ));
    }

    if msg.contains("SAML enforcement") || msg.contains("SAML single sign-on") {
        return Some(format!(
            "Your token needs SAML SSO authorization for the {} org. Open your PAT in GitHub settings and click 'Configure SSO' -> 'Authorize' for this org.",
            org_label
        ));
    }

    None
}

pub(crate) fn format_github_collection_error(
    status: StatusCode,
    body: &str,
    owner: &str,
    repo: &str,
) -> String {
    let detail = github_error_detail(body);
    match (status.as_u16(), detail) {
        (404, _) => format!(
            "Repository not found -- your token may not have access to {}/{}",
            owner, repo
        ),
        (401, _) => "GitHub token is invalid or expired".into(),
        (403, Some(msg)) => rewrite_org_restriction(&msg, Some(owner))
            .unwrap_or_else(|| format!("Access denied: {}", msg)),
        (_, Some(msg)) => format!("GitHub API error {}: {}", status, msg),
        (_, None) => format!("GitHub API error: {}", status),
    }
}

pub(crate) fn format_github_detail_error(status: StatusCode, body: &str) -> String {
    match github_error_detail(body) {
        Some(msg) => {
            if status.as_u16() == 403 {
                if let Some(rewritten) = rewrite_org_restriction(&msg, None) {
                    return rewritten;
                }
            }
            format!("GitHub API error {}: {}", status, msg)
        }
        None => format!("GitHub API error: {}", status),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_next_link_from_multi_relation_header() {
        let header = concat!(
            "<https://api.github.com/repositories/1/issues?page=1>; rel=\"prev\", ",
            "<https://api.github.com/repositories/1/issues?page=3>; rel=\"next\", ",
            "<https://api.github.com/repositories/1/issues?page=8>; rel=\"last\""
        );
        assert_eq!(
            parse_next_link(header).as_deref(),
            Some("https://api.github.com/repositories/1/issues?page=3")
        );
    }

    #[test]
    fn pagination_rejects_non_github_api_urls() {
        assert!(is_supported_github_api_url(
            "https://api.github.com/repos/owner/repo/issues?page=2"
        ));
        assert!(!is_supported_github_api_url(
            "https://example.com/steal-token?page=2"
        ));
        assert!(!is_supported_github_api_url(
            "http://api.github.com/repos/x/y"
        ));
    }

    #[test]
    fn parses_the_last_page_number() {
        let header = concat!(
            "<https://api.github.com/repositories/1/pulls?state=open&page=2>; rel=\"next\", ",
            "<https://api.github.com/repositories/1/pulls?state=open&page=7>; rel=\"last\""
        );
        assert_eq!(parse_last_page(header), Some(7));
        assert_eq!(
            parse_last_page("<https://api.github.com/x?page=1>; rel=\"prev\""),
            None
        );
    }

    #[test]
    fn page_urls_replace_or_add_the_page_parameter() {
        let first = "https://api.github.com/repos/o/r/pulls?state=open&per_page=100&sort=updated";
        assert_eq!(page_url(first, 1), first);
        assert_eq!(
            page_url(first, 3),
            "https://api.github.com/repos/o/r/pulls?state=open&per_page=100&sort=updated&page=3"
        );
        assert_eq!(
            page_url(&page_url(first, 3), 4),
            "https://api.github.com/repos/o/r/pulls?state=open&per_page=100&sort=updated&page=4"
        );
        assert_eq!(
            page_url("https://api.github.com/x", 2),
            "https://api.github.com/x?page=2"
        );
    }

    #[test]
    fn parses_rate_limit_and_retry_headers() {
        let mut headers = http_client::http::HeaderMap::new();
        headers.insert("x-ratelimit-limit", "5000".parse().unwrap());
        headers.insert("x-ratelimit-remaining", "0".parse().unwrap());
        headers.insert("x-ratelimit-reset", "1750000000".parse().unwrap());
        headers.insert("x-ratelimit-resource", "core".parse().unwrap());
        headers.insert("retry-after", "60".parse().unwrap());

        assert_eq!(
            parse_rate_limit(&headers),
            GithubRateLimit {
                limit: Some(5000),
                remaining: Some(0),
                reset_epoch_seconds: Some(1_750_000_000),
                retry_after_seconds: Some(60),
                resource: Some("core".into()),
            }
        );
    }

    #[test]
    fn exhausted_rate_limit_error_surfaces_reset_time() {
        let exhausted = GithubRateLimit {
            remaining: Some(0),
            reset_epoch_seconds: Some(1_750_000_000),
            ..Default::default()
        };
        let message = format_rate_limited_error("Access denied".into(), &exhausted);
        assert!(message.contains("rate limit resets"));
        assert!(message.contains("1750000000"));
        assert!(!github_auth_required(StatusCode::FORBIDDEN, &exhausted));
    }

    fn quota(limit: u64, remaining: u64, reset: u64) -> GithubRateLimit {
        GithubRateLimit {
            limit: Some(limit),
            remaining: Some(remaining),
            reset_epoch_seconds: Some(reset),
            ..Default::default()
        }
    }

    #[test]
    fn requests_pause_below_the_reserve_until_the_reset() {
        let now = 1_000;
        assert_eq!(
            rate_limit_pause_until(&quota(5000, 49, 4_600), now),
            Some(4_600)
        );
        assert_eq!(rate_limit_pause_until(&quota(5000, 50, 4_600), now), None);
        // Anonymous: a tenth of 60 is held back, not 50 of it.
        assert_eq!(rate_limit_pause_until(&quota(60, 30, 4_600), now), None);
        assert_eq!(
            rate_limit_pause_until(&quota(60, 5, 4_600), now),
            Some(4_600)
        );
        // Search: 30 a minute, so the reserve is 3.
        assert_eq!(rate_limit_pause_until(&quota(30, 10, 1_060), now), None);
        assert_eq!(
            rate_limit_pause_until(&quota(30, 2, 1_060), now),
            Some(1_060)
        );
    }

    #[test]
    fn a_reset_already_past_or_missing_headers_never_pause() {
        assert_eq!(rate_limit_pause_until(&quota(5000, 0, 900), 1_000), None);
        assert_eq!(
            rate_limit_pause_until(&GithubRateLimit::default(), 1_000),
            None
        );
    }

    #[test]
    fn retry_after_pauses_for_that_long() {
        let rate_limit = GithubRateLimit {
            retry_after_seconds: Some(60),
            ..Default::default()
        };
        assert_eq!(rate_limit_pause_until(&rate_limit, 1_000), Some(1_060));
    }

    #[test]
    fn the_tighter_observation_wins() {
        let loose = quota(5000, 4000, 10);
        let tight = quota(5000, 3990, 10);
        assert_eq!(loose.clone().tighter(tight.clone()), tight);
        assert_eq!(tight.clone().tighter(loose), tight);
        assert_eq!(GithubRateLimit::default().tighter(tight.clone()), tight);
    }

    #[test]
    fn search_requests_count_against_the_search_bucket() {
        assert_eq!(
            api_resource_for_url("https://api.github.com/search/issues?q=x"),
            "search"
        );
        assert_eq!(
            api_resource_for_url("https://api.github.com/repos/o/r/pulls"),
            "core"
        );
    }

    fn provider(host: &str, token: Option<&str>) -> rgitui_settings::GitProviderRuntime {
        rgitui_settings::GitProviderRuntime {
            host: host.into(),
            token: token.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn the_first_github_account_with_a_token_supplies_it() {
        let providers = [
            provider("gitlab.com", Some("gitlab-token")),
            provider("github.com", None),
            provider("GitHub.com", Some("")),
            provider("github.com", Some("real-token")),
        ];
        assert_eq!(github_token_from(&providers).as_deref(), Some("real-token"));
        assert_eq!(github_token_from(&providers[..3]), None);
    }

    #[test]
    fn only_401_and_404_invalidate_the_cache() {
        let error = |status| GithubCollectionError {
            status: Some(status),
            ..GithubCollectionError::transport(String::new())
        };
        assert!(error(401).invalidates_cache());
        assert!(error(404).invalidates_cache());
        assert!(!error(403).invalidates_cache());
        assert!(!error(500).invalidates_cache());
        assert!(!GithubCollectionError::transport(String::new()).invalidates_cache());
    }

    #[test]
    fn collection_error_prefers_repo_not_found_message_for_404s() {
        let error = format_github_collection_error(
            StatusCode::NOT_FOUND,
            r#"{"message":"Not Found"}"#,
            "noahbclarkson",
            "rgitui",
        );

        assert_eq!(
            error,
            "Repository not found -- your token may not have access to noahbclarkson/rgitui"
        );
    }

    #[test]
    fn collection_error_maps_unauthorized_to_token_message() {
        let error = format_github_collection_error(
            StatusCode::UNAUTHORIZED,
            r#"{"message":"Bad credentials"}"#,
            "noahbclarkson",
            "rgitui",
        );

        assert_eq!(error, "GitHub token is invalid or expired");
    }

    #[test]
    fn collection_error_includes_forbidden_detail() {
        let error = format_github_collection_error(
            StatusCode::FORBIDDEN,
            r#"{"message":"Resource not accessible by integration"}"#,
            "noahbclarkson",
            "rgitui",
        );

        assert_eq!(
            error,
            "Access denied: Resource not accessible by integration"
        );
    }

    #[test]
    fn collection_error_rewrites_oauth_app_restrictions() {
        let body = r#"{"message":"Although you appear to have the correct authorization credentials, the `acme` organization has enabled OAuth App access restrictions, meaning that data access to third-parties is limited. For more information on these restrictions, including how to enable this app, visit https://docs.github.com/articles/restricting-access-to-your-organizations-data/"}"#;
        let error = format_github_collection_error(StatusCode::FORBIDDEN, body, "acme", "widgets");
        assert!(error.contains("'acme' org restricts third-party app access"));
        assert!(error.contains("Personal access tokens"));
        assert!(!error.contains("OAuth App access restrictions"));
    }

    #[test]
    fn collection_error_rewrites_saml_sso_enforcement() {
        let body = r#"{"message":"Resource protected by organization SAML enforcement. You must grant your personal token access to this organization."}"#;
        let error = format_github_collection_error(StatusCode::FORBIDDEN, body, "acme", "widgets");
        assert!(error.contains("SAML SSO authorization"));
        assert!(error.contains("'acme' org"));
        assert!(error.contains("Configure SSO"));
    }

    #[test]
    fn detail_error_rewrites_oauth_app_restrictions_without_owner() {
        let body = r#"{"message":"the `acme` organization has enabled OAuth App access restrictions, meaning that data access to third-parties is limited."}"#;
        let error = format_github_detail_error(StatusCode::FORBIDDEN, body);
        assert!(error.contains("third-party app access"));
        assert!(error.contains("Personal access tokens"));
    }

    #[test]
    fn detail_error_rewrites_saml_sso_without_owner() {
        let body = r#"{"message":"Resource protected by organization SAML enforcement."}"#;
        let error = format_github_detail_error(StatusCode::FORBIDDEN, body);
        assert!(error.contains("SAML SSO authorization"));
        assert!(error.contains("Configure SSO"));
    }

    #[test]
    fn detail_error_falls_back_to_plain_status_without_json_message() {
        let error = format_github_detail_error(StatusCode::BAD_GATEWAY, "upstream exploded");

        assert_eq!(error, "GitHub API error: 502 Bad Gateway");
    }

    #[test]
    fn error_detail_returns_none_when_json_has_no_message_field() {
        let result = github_error_detail(r#"{"error":"rate limit"}"#);
        assert_eq!(result, None);
    }

    #[test]
    fn error_detail_returns_none_for_non_json_body() {
        let result = github_error_detail("Internal Server Error");
        assert_eq!(result, None);
    }

    #[test]
    fn error_detail_returns_none_for_empty_body() {
        let result = github_error_detail("");
        assert_eq!(result, None);
    }

    #[test]
    fn error_detail_extracts_message_from_valid_json() {
        let result =
            github_error_detail(r#"{"message":"semi-authenticated request limit reached"}"#);
        assert_eq!(
            result,
            Some("semi-authenticated request limit reached".into())
        );
    }

    #[test]
    fn collection_error_forbidden_without_detail_message() {
        // 403 with no body / no message key should fall through to the catch-all
        let error = format_github_collection_error(
            StatusCode::FORBIDDEN,
            r#"{"error":"forbidden"}"#,
            "owner",
            "repo",
        );
        assert_eq!(error, "GitHub API error: 403 Forbidden");
    }

    #[test]
    fn collection_error_server_error_with_message() {
        let error = format_github_collection_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"message":"Something went wrong"}"#,
            "owner",
            "repo",
        );
        assert_eq!(
            error,
            "GitHub API error 500 Internal Server Error: Something went wrong"
        );
    }

    #[test]
    fn collection_error_server_error_without_message() {
        let error = format_github_collection_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "retry later",
            "owner",
            "repo",
        );
        assert_eq!(error, "GitHub API error: 503 Service Unavailable");
    }

    #[test]
    fn detail_error_server_error_with_json_message() {
        let error = format_github_detail_error(
            StatusCode::GATEWAY_TIMEOUT,
            r#"{"message":"Request timed out"}"#,
        );
        assert_eq!(
            error,
            "GitHub API error 504 Gateway Timeout: Request timed out"
        );
    }

    #[test]
    fn detail_error_non_json_body_falls_back_to_status() {
        let error = format_github_detail_error(StatusCode::NOT_IMPLEMENTED, "NotImplemented");
        assert_eq!(error, "GitHub API error: 501 Not Implemented");
    }
}
