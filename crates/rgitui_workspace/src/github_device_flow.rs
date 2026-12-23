//! GitHub's OAuth device flow: rgitui asks for a code, the user enters it at
//! github.com/login/device, and rgitui polls until GitHub hands over a token.
//!
//! The OAuth app is registered with github.com, so this flow only signs in to
//! github.com. A GitHub Enterprise Server host needs a token pasted instead.

use crate::github_api::send_to_github;
use gpui::http_client::{AsyncBody, HttpClient, Method, Request};
use serde::Deserialize;
use std::sync::Arc;

const GITHUB_CLIENT_ID: &str = "Ov23liZmUKi2hDtDEiWq";
const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const GITHUB_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
/// `repo` for private repositories, `workflow` so a push may touch
/// `.github/workflows`, `read:org` for organisation membership and SSO.
pub const GITHUB_SCOPES: &[&str] = &["repo", "workflow", "read:org"];
/// The only host the device flow can sign in to.
pub const DEVICE_FLOW_HOST: &str = "github.com";

/// Whether browser sign-in works for an account on `host`.
pub fn supports_device_flow(host: &str) -> bool {
    host.trim().eq_ignore_ascii_case(DEVICE_FLOW_HOST)
}

/// `value` encoded for an `application/x-www-form-urlencoded` body.
fn form_encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn device_code_request_body() -> String {
    format!(
        "client_id={GITHUB_CLIENT_ID}&scope={}",
        form_encode(&GITHUB_SCOPES.join(" "))
    )
}

#[derive(Debug, Deserialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Deserialize)]
struct TokenPollResponse {
    access_token: Option<String>,
    token_type: Option<String>,
    error: Option<String>,
}

/// Why the device flow stopped without a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceFlowError {
    /// The code ran out before it was entered.
    Expired,
    /// The user declined on github.com.
    Denied,
    /// GitHub answered with an error code of its own.
    Github(String),
    /// GitHub could not be reached, or its answer could not be read.
    Transport(String),
}

pub async fn request_device_code(
    http: Arc<dyn HttpClient>,
) -> Result<DeviceCodeResponse, DeviceFlowError> {
    let request = Request::builder()
        .method(Method::POST)
        .uri(GITHUB_DEVICE_CODE_URL)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded");
    let body = AsyncBody::from(device_code_request_body().into_bytes());
    let (_, answer) = send_to_github(&http, request, body)
        .await
        .map_err(|e| DeviceFlowError::Transport(format!("{e:#}")))?;
    serde_json::from_str(&answer).map_err(|e| DeviceFlowError::Transport(e.to_string()))
}

#[derive(Debug, PartialEq, Eq)]
pub enum PollResult {
    Pending,
    SlowDown,
    Token(String),
}

fn token_poll_response_to_result(poll: TokenPollResponse) -> Result<PollResult, DeviceFlowError> {
    if let Some(token) = poll.access_token {
        if poll.token_type.is_some() && !token.is_empty() {
            return Ok(PollResult::Token(token));
        }
    }

    match poll.error.as_deref() {
        Some("authorization_pending") => Ok(PollResult::Pending),
        Some("slow_down") => Ok(PollResult::SlowDown),
        Some("expired_token") => Err(DeviceFlowError::Expired),
        Some("access_denied") => Err(DeviceFlowError::Denied),
        Some(err) => Err(DeviceFlowError::Github(err.to_string())),
        None => Err(DeviceFlowError::Github("unexpected_response".to_string())),
    }
}

/// Ask once whether the user has entered the code.
///
/// A poll that gets no answer, or one that is not GitHub's, leaves the
/// question open: the code is still good, and the user may be entering it on
/// a phone while this machine changes network. The caller stops when the code
/// runs out.
pub async fn poll_for_token(
    http: Arc<dyn HttpClient>,
    device_code: &str,
) -> Result<PollResult, DeviceFlowError> {
    let body = format!(
        "client_id={GITHUB_CLIENT_ID}&device_code={}&grant_type={}",
        form_encode(device_code),
        form_encode("urn:ietf:params:oauth:grant-type:device_code")
    );
    let request = Request::builder()
        .method(Method::POST)
        .uri(GITHUB_TOKEN_URL)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded");
    let answer = match send_to_github(&http, request, AsyncBody::from(body.into_bytes())).await {
        Ok((_, answer)) => answer,
        Err(error) => {
            log::warn!("GitHub sign-in: a poll got no answer: {error:#}");
            return Ok(PollResult::Pending);
        }
    };
    match serde_json::from_str::<TokenPollResponse>(&answer) {
        Ok(poll) => token_poll_response_to_result(poll),
        Err(error) => {
            log::warn!("GitHub sign-in: a poll got an unreadable answer: {error}");
            Ok(PollResult::Pending)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_device_code_response_deserialize() {
        let json = r#"{
            "device_code": "ABCD1234",
            "user_code": "EFGH-5678",
            "verification_uri": "https://github.com/login/device",
            "expires_in": 900,
            "interval": 5
        }"#;
        let resp: DeviceCodeResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.device_code, "ABCD1234");
        assert_eq!(resp.user_code, "EFGH-5678");
        assert_eq!(resp.verification_uri, "https://github.com/login/device");
        assert_eq!(resp.expires_in, 900);
        assert_eq!(resp.interval, 5);
    }

    #[test]
    fn test_device_code_response_requires_interval() {
        let json = r#"{
            "device_code": "ABCD1234",
            "user_code": "EFGH-5678",
            "verification_uri": "https://github.com/login/device",
            "expires_in": 900
        }"#;
        let result: Result<DeviceCodeResponse, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_poll_result_pending() {
        let json = r#"{
            "error": "authorization_pending",
            "access_token": null
        }"#;
        let poll: TokenPollResponse = serde_json::from_str(json).unwrap();
        assert_eq!(poll.error.as_deref(), Some("authorization_pending"));
        assert!(poll.access_token.is_none());
    }

    #[test]
    fn test_poll_result_slow_down() {
        let json = r#"{
            "error": "slow_down",
            "access_token": null
        }"#;
        let poll: TokenPollResponse = serde_json::from_str(json).unwrap();
        assert_eq!(poll.error.as_deref(), Some("slow_down"));
    }

    #[test]
    fn test_poll_result_token() {
        let json = r#"{
            "access_token": "gho_sekret123",
            "token_type": "Bearer"
        }"#;
        let poll: TokenPollResponse = serde_json::from_str(json).unwrap();
        assert_eq!(poll.access_token.as_deref(), Some("gho_sekret123"));
        assert_eq!(poll.token_type.as_deref(), Some("Bearer"));
    }

    #[test]
    fn test_poll_result_empty_token_is_rejected() {
        // Empty string token should be treated as no token (logic in poll_for_token)
        let poll = TokenPollResponse {
            access_token: Some("".to_string()),
            token_type: Some("Bearer".to_string()),
            error: None,
        };
        assert_eq!(
            token_poll_response_to_result(poll),
            Err(DeviceFlowError::Github("unexpected_response".to_string()))
        );
    }

    #[test]
    fn test_poll_result_missing_token_type_is_rejected() {
        let poll = TokenPollResponse {
            access_token: Some("gho_sekret123".to_string()),
            token_type: None,
            error: None,
        };
        assert_eq!(
            token_poll_response_to_result(poll),
            Err(DeviceFlowError::Github("unexpected_response".to_string()))
        );
    }

    #[test]
    fn expiry_and_refusal_are_typed() {
        let poll = |error: &str| TokenPollResponse {
            access_token: None,
            token_type: None,
            error: Some(error.to_string()),
        };
        assert_eq!(
            token_poll_response_to_result(poll("expired_token")),
            Err(DeviceFlowError::Expired)
        );
        assert_eq!(
            token_poll_response_to_result(poll("access_denied")),
            Err(DeviceFlowError::Denied)
        );
    }

    #[test]
    fn the_sign_in_asks_for_workflow_and_org_access() {
        assert_eq!(
            device_code_request_body(),
            format!("client_id={GITHUB_CLIENT_ID}&scope=repo%20workflow%20read%3Aorg")
        );
    }

    #[test]
    fn only_github_com_signs_in_through_the_browser() {
        assert!(supports_device_flow("github.com"));
        assert!(supports_device_flow(" GitHub.com "));
        assert!(!supports_device_flow("github.acme.corp"));
        assert!(!supports_device_flow("gitlab.com"));
    }

    #[test]
    fn test_poll_result_expired_token_error() {
        let json = r#"{
            "error": "expired_token"
        }"#;
        let poll: TokenPollResponse = serde_json::from_str(json).unwrap();
        assert_eq!(poll.error.as_deref(), Some("expired_token"));
    }

    #[test]
    fn test_poll_result_access_denied() {
        let json = r#"{
            "error": "access_denied"
        }"#;
        let poll: TokenPollResponse = serde_json::from_str(json).unwrap();
        assert_eq!(poll.error.as_deref(), Some("access_denied"));
    }

    /// Gives every request the same answer, or none, as a dropped network does.
    struct Stub(Option<&'static str>);

    impl HttpClient for Stub {
        fn user_agent(&self) -> Option<&gpui::http_client::http::HeaderValue> {
            None
        }

        fn proxy(&self) -> Option<&gpui::http_client::Url> {
            None
        }

        fn send(
            &self,
            _: Request<AsyncBody>,
        ) -> futures::future::BoxFuture<
            'static,
            anyhow::Result<gpui::http_client::Response<AsyncBody>>,
        > {
            let answer = self.0;
            Box::pin(async move {
                match answer {
                    Some(answer) => Ok(gpui::http_client::Response::new(answer.into())),
                    None => Err(anyhow::anyhow!("network is unreachable")),
                }
            })
        }
    }

    #[test]
    fn a_dropped_poll_leaves_the_code_waiting() {
        let poll = |answer| {
            futures::executor::block_on(poll_for_token(Arc::new(Stub(answer)), "device-code"))
        };
        assert_eq!(poll(None), Ok(PollResult::Pending));
        assert_eq!(
            poll(Some("<html>Sign in to hotel wifi</html>")),
            Ok(PollResult::Pending)
        );
        assert_eq!(
            poll(Some(r#"{"error":"access_denied"}"#)),
            Err(DeviceFlowError::Denied)
        );
        assert_eq!(
            poll(Some(r#"{"access_token":"gho_x","token_type":"bearer"}"#)),
            Ok(PollResult::Token("gho_x".into()))
        );
    }
}
