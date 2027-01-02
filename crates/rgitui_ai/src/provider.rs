//! Endpoint resolution and request-body construction, per provider.
//!
//! Everything here is a pure function over `(provider, model, …)` so the shape
//! of every outgoing request is unit-testable without a network, a display, or
//! an API key. The Anthropic tool loop shipping an empty `messages` array —
//! which meant that provider had never once worked — is precisely the class of
//! bug these functions exist to make visible.

use gpui::SharedString;
use rgitui_i18n::t;
use rgitui_settings::{AiEndpoint, AiProvider, AiSettings};
use serde_json::Value;

/// Attribution headers for OpenRouter's public model leaderboard. Optional and
/// never functional; the user can turn them off in Settings.
pub(crate) const OPENROUTER_ATTRIBUTION: &[(&str, &str)] = &[
    ("HTTP-Referer", "https://github.com/noahbclarkson/rgitui"),
    ("X-Title", "rgitui"),
];

/// How a provider expects the API key to be presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthStyle {
    /// `Authorization: Bearer <key>`
    Bearer,
    /// `x-api-key: <key>` plus `anthropic-version`
    AnthropicHeader,
    /// `x-goog-api-key: <key>`. Deliberately a header and not the `?key=`
    /// query parameter the code used to build: query strings land in proxy
    /// logs, TLS-inspecting middleboxes and any error path that prints a URL.
    GoogleHeader,
}

/// How this provider expects its API key to be presented.
pub(crate) fn auth_style(provider: AiProvider) -> AuthStyle {
    match provider {
        AiProvider::Gemini => AuthStyle::GoogleHeader,
        AiProvider::Anthropic => AuthStyle::AnthropicHeader,
        AiProvider::OpenAi
        | AiProvider::DeepSeek
        | AiProvider::OpenRouter
        | AiProvider::AiApiNetwork
        | AiProvider::Local => AuthStyle::Bearer,
    }
}

/// Where a local server is looked for when no base URL is set: Ollama's
/// OpenAI-compatible API, the most common local setup.
pub const LOCAL_DEFAULT_BASE_URL: &str = "http://localhost:11434/v1";

/// A local server's address, as offered in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalPreset {
    pub name: &'static str,
    pub base_url: &'static str,
}

/// The local servers Settings offers to fill in.
pub const LOCAL_PRESETS: &[LocalPreset] = &[
    LocalPreset {
        name: "Ollama",
        base_url: LOCAL_DEFAULT_BASE_URL,
    },
    LocalPreset {
        name: "LM Studio",
        base_url: "http://localhost:1234/v1",
    },
    LocalPreset {
        name: "llama.cpp",
        base_url: "http://localhost:8080/v1",
    },
];

/// A resolved OpenAI-compatible chat endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenAiCompatEndpoint {
    /// Human-readable name used in user-facing error messages.
    pub provider: AiProvider,
    pub url: String,
    /// Appended after `Authorization` and `Content-Type`.
    pub extra_headers: Vec<(&'static str, &'static str)>,
}

/// The built-in chat-completions URL for an OpenAI-compatible provider.
fn builtin_openai_compat_url(provider: AiProvider) -> &'static str {
    match provider {
        AiProvider::OpenAi => "https://api.openai.com/v1/chat/completions",
        AiProvider::DeepSeek => "https://api.deepseek.com/chat/completions",
        AiProvider::OpenRouter => "https://openrouter.ai/api/v1/chat/completions",
        AiProvider::AiApiNetwork => "https://api.aiapi.network/v1/chat/completions",
        AiProvider::Local => "http://localhost:11434/v1/chat/completions",
        // Gemini and Anthropic have their own request shapes and never route
        // through here; the OpenAI URL is the only sane placeholder and the
        // caller is guarded by `is_openai_compatible`.
        AiProvider::Gemini | AiProvider::Anthropic => "https://api.openai.com/v1/chat/completions",
    }
}

/// Resolve the endpoint for an OpenAI-compatible provider, honouring a
/// validated base URL when one is set.
///
/// The override applies only to this family: Gemini and Anthropic keep their
/// fixed endpoints, so pointing the field at a gateway can never silently
/// redirect a request the gateway does not understand.
pub(crate) fn openai_compat_endpoint(
    provider: AiProvider,
    endpoint: &AiEndpoint,
    openrouter_attribution: bool,
) -> OpenAiCompatEndpoint {
    let url = match normalize_base_url(endpoint) {
        Some(base) if provider.is_openai_compatible() => format!("{base}/chat/completions"),
        _ => builtin_openai_compat_url(provider).to_string(),
    };

    let extra_headers = if provider == AiProvider::OpenRouter && openrouter_attribution {
        OPENROUTER_ATTRIBUTION.to_vec()
    } else {
        Vec::new()
    };

    OpenAiCompatEndpoint {
        provider,
        url,
        extra_headers,
    }
}

/// Trim a user-supplied base URL to the form the endpoint builder expects:
/// no trailing slash, and no trailing `/chat/completions` the user may have
/// pasted from a curl example. Returns `None` for an empty field, which means
/// "use the built-in URL".
///
/// A value that would be rejected in Settings is treated the same way. This is
/// the one choke point every consumer goes through, so a plain-`http` gateway
/// cannot become a live endpoint by a route that skips the field's validation
/// — a hand-edited `settings.json` included.
fn normalize_base_url(endpoint: &AiEndpoint) -> Option<String> {
    let base_url = endpoint.base_url.as_str();
    if validate_base_url(base_url, endpoint.allow_insecure_http).is_err() {
        return None;
    }
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let trimmed = trimmed
        .strip_suffix("/chat/completions")
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Why a base URL was rejected, phrased as something the user can act on.
/// Settings shows this inline; nothing is persisted until it passes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseUrlError {
    NotAUrl,
    /// Plain `http://` to a public host.
    InsecureScheme,
    /// Plain `http://` to a private-network host, without the opt-in.
    PrivateHttpNotAllowed,
    HasQueryOrFragment,
    HasUserinfo,
}

impl BaseUrlError {
    pub fn message(&self) -> SharedString {
        match self {
            BaseUrlError::NotAUrl => t!("ai.base_url.not_a_url"),
            BaseUrlError::InsecureScheme => t!("ai.base_url.insecure"),
            BaseUrlError::PrivateHttpNotAllowed => t!("ai.base_url.private_http"),
            BaseUrlError::HasQueryOrFragment => t!("ai.base_url.query"),
            BaseUrlError::HasUserinfo => t!("ai.base_url.userinfo"),
        }
    }
}

/// Validate a user-supplied base URL.
///
/// An empty field is valid and means "use the built-in URL"; the default is
/// deliberately never stored in the field, so it cannot freeze at whatever
/// shipped. Plain `http://` is accepted for loopback always, for a private
/// network address only with `allow_private_http`, and never for anything
/// else: the API key and the staged diff travel in that request.
pub fn validate_base_url(value: &str, allow_private_http: bool) -> Result<(), BaseUrlError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(BaseUrlError::HasQueryOrFragment);
    }

    let (scheme, rest) = match trimmed.split_once("://") {
        Some(parts) => parts,
        None => return Err(BaseUrlError::NotAUrl),
    };
    let authority = rest.split('/').next().unwrap_or("");
    // `http://localhost:80@evil.example/v1` is a remote URL: everything before
    // the `@` is userinfo, not the host. Accepting it would have let the
    // loopback exemption below wave through a plaintext request to
    // `evil.example` carrying the API key and the staged diff.
    if authority.contains('@') {
        return Err(BaseUrlError::HasUserinfo);
    }
    let host = authority;
    if host.is_empty() || host.starts_with(':') {
        return Err(BaseUrlError::NotAUrl);
    }

    match scheme.to_ascii_lowercase().as_str() {
        "https" => Ok(()),
        // Ollama's `/v1` on the loopback interface is the main local case, and
        // it does not serve TLS.
        "http" if is_loopback_host(host) => Ok(()),
        "http" if is_private_network_host(host) => match allow_private_http {
            true => Ok(()),
            false => Err(BaseUrlError::PrivateHttpNotAllowed),
        },
        "http" => Err(BaseUrlError::InsecureScheme),
        _ => Err(BaseUrlError::NotAUrl),
    }
}

/// Whether `host` (with any port) is an RFC 1918 address or a `.local` mDNS
/// name — somewhere on the user's own network.
pub fn is_private_network_host(host: &str) -> bool {
    let host = host_without_port(host);
    if let Ok(address) = host.parse::<std::net::Ipv4Addr>() {
        return address.is_private();
    }
    let lower = host.to_ascii_lowercase();
    lower.len() > ".local".len() && lower.ends_with(".local")
}

/// The host of an authority, with any port removed.
///
/// Cannot simply split at the first colon: `[::1]:11434` is a bracketed IPv6
/// literal, and splitting that way yields `"["`, which then fails every
/// loopback comparison and rejects a valid local gateway.
fn host_without_port(authority: &str) -> &str {
    match authority.strip_prefix('[') {
        Some(rest) => rest.split_once(']').map_or(rest, |(inner, _)| inner),
        None => authority
            .split_once(':')
            .map_or(authority, |(host, _)| host),
    }
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host_without_port(host), "localhost" | "127.0.0.1" | "::1")
}

/// The host a request will actually reach, for the settings warning that says
/// plainly where the user's API key is being sent.
pub fn effective_host(provider: AiProvider, endpoint: &AiEndpoint) -> String {
    match normalize_base_url(endpoint) {
        Some(base) if provider.is_openai_compatible() => base
            .split_once("://")
            .map(|(_, rest)| rest.split('/').next().unwrap_or(rest).to_string())
            .unwrap_or(base),
        _ => provider.default_host().to_string(),
    }
}

/// Whether `endpoint` actually redirects this provider's requests. A local
/// server is always a custom endpoint, set or defaulted.
pub fn uses_custom_endpoint(provider: AiProvider, endpoint: &AiEndpoint) -> bool {
    provider == AiProvider::Local
        || (provider.is_openai_compatible() && normalize_base_url(endpoint).is_some())
}

/// Whether a request can be sent at all without a stored API key.
///
/// A custom endpoint may be a keyless local service — Ollama's `/v1` is the
/// motivating case — so demanding a credential there turns a configuration the
/// app supports into one reachable only by inventing a dummy key.
pub fn requires_api_key(provider: AiProvider, endpoint: &AiEndpoint) -> bool {
    !uses_custom_endpoint(provider, endpoint)
}

/// Whether the saved AI configuration has the credential it needs to run.
///
/// The three entry points that gate the AI button share this so they cannot
/// disagree about whether a keyless gateway counts as configured.
pub fn ai_credentials_ready(settings: &AiSettings, has_stored_key: bool) -> bool {
    has_stored_key
        || !requires_api_key(settings.provider, &settings.endpoint_for(settings.provider))
}

/// The `/models` URL for an OpenAI-compatible provider pointed at a gateway,
/// or `None` when the provider's built-in catalogue URL applies.
///
/// The catalogue used to be fetched from the official host unconditionally,
/// so opening the AI settings sent a gateway-only key to OpenAI and then
/// reported the provider as unreachable — while generation itself was
/// correctly reaching the gateway all along.
pub(crate) fn openai_compat_models_url(
    provider: AiProvider,
    endpoint: &AiEndpoint,
) -> Option<String> {
    if !provider.is_openai_compatible() {
        return None;
    }
    match normalize_base_url(endpoint) {
        Some(base) => Some(format!("{base}/models")),
        None if provider == AiProvider::Local => Some(format!("{LOCAL_DEFAULT_BASE_URL}/models")),
        None => None,
    }
}

/// The Gemini `generateContent` URL. The key travels in a header, never here.
pub(crate) fn gemini_endpoint(model: &str) -> String {
    format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent")
}

pub(crate) const ANTHROPIC_ENDPOINT: &str = "https://api.anthropic.com/v1/messages";
pub(crate) const ANTHROPIC_VERSION: &str = "2023-06-01";

/// The parts of a request body that do not change between round trips.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RequestShape<'a> {
    pub model: &'a str,
    /// The system prompt.
    pub prompt: &'a str,
    /// The user turn that opens every conversation. Anthropic rejects an
    /// empty `messages` array with a 400.
    pub opening_turn: &'a str,
    pub temperature: f32,
    pub max_tokens: u32,
    /// The request goes to a server the user named rather than to the
    /// provider's own.
    pub custom_endpoint: bool,
}

/// The least room a model that reasons before it answers is given. Its
/// reasoning counts against the limit, so the few thousand tokens that suit a
/// commit message can be gone before the first word of one. A ceiling, not a
/// target: only what is written is billed.
const REASONING_OUTPUT_TOKENS: u32 = 16_000;

/// The version in a Claude model id: `(4, 6)` for `claude-sonnet-4-6`, `(3, 5)`
/// for `claude-3-5-sonnet-20241022`. A snapshot date is not part of it.
fn claude_version(model: &str) -> Option<(u32, u32)> {
    let mut numbers = model
        .strip_prefix("claude-")?
        .split('-')
        .filter(|part| part.len() <= 2)
        .filter_map(|part| part.parse().ok());
    Some((numbers.next()?, numbers.next().unwrap_or(0)))
}

/// Whether a Claude model still lets a request choose its temperature. Every
/// one after 4.6 answers with a 400.
fn claude_accepts_temperature(model: &str) -> bool {
    claude_version(model).is_some_and(|version| version <= (4, 6))
}

/// Whether a Claude model thinks unless told not to, as every one from 5 on
/// does.
fn claude_reasons(model: &str) -> bool {
    claude_version(model).is_some_and(|version| version >= (5, 0))
}

/// Whether an OpenAI model answers straight away. The ones that reason first
/// accept no temperature but their default.
fn openai_answers_directly(model: &str) -> bool {
    ["gpt-3.5", "gpt-4", "chatgpt-4o"]
        .iter()
        .any(|family| model.starts_with(family))
}

/// `body` without what the provider's `error` says it does not accept, or
/// `None` when the error is about something else.
///
/// Model families differ in which parameters they take, and a gateway or a
/// model released after this build cannot be told by its name.
pub(crate) fn body_without_rejected_parameter(body: &Value, error: &str) -> Option<Value> {
    let mut body = body.clone();
    let fields = body.as_object_mut()?;
    if error.contains("temperature") && fields.remove("temperature").is_some() {
        return Some(body);
    }
    if error.contains("max_completion_tokens") {
        let limit = fields.remove("max_tokens")?;
        fields.insert("max_completion_tokens".to_string(), limit);
        return Some(body);
    }
    None
}

/// Anthropic's temperature range ends at 1.
const ANTHROPIC_MAX_TEMPERATURE: f32 = 1.0;

/// Prompt length below which an Anthropic cache breakpoint is not worth
/// writing. The smallest minimum cacheable prefix across the models offered is
/// 2048 tokens; at roughly four bytes a token this clears it with margin.
const MIN_CACHEABLE_PROMPT_BYTES: usize = 10_000;

/// Whether the model may call the declared tools on this round trip.
///
/// The tools stay declared either way: a conversation that already contains
/// tool calls and their results is rejected by Anthropic if the definitions
/// they refer to are gone, so the last round withholds them by asking the
/// provider to refuse a call rather than by dropping the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolUse {
    Allowed,
    Withheld,
}

/// Build the request body for one round trip.
///
/// `messages` is the conversation so far — empty on the first iteration, which
/// is the case every provider must handle by seeding an opening turn.
pub(crate) fn build_request_body(
    provider: AiProvider,
    shape: &RequestShape<'_>,
    tools: Option<&Value>,
    tool_use: ToolUse,
    messages: &[Value],
) -> Value {
    let RequestShape {
        model,
        prompt,
        opening_turn,
        temperature,
        max_tokens,
        custom_endpoint,
    } = *shape;
    match provider {
        AiProvider::Gemini => {
            let mut contents: Vec<Value> = vec![serde_json::json!({
                "role": "user",
                "parts": [{ "text": prompt }]
            })];
            contents.extend(messages.iter().cloned());
            let mut body = serde_json::json!({
                "contents": contents,
                "generationConfig": {
                    "temperature": temperature,
                    "maxOutputTokens": max_tokens,
                    "topP": 0.8
                }
            });
            if let Some(tools) = tools {
                body["tools"] = serde_json::json!([tools]);
                if tool_use == ToolUse::Withheld {
                    body["toolConfig"] = serde_json::json!({
                        "functionCallingConfig": { "mode": "NONE" }
                    });
                }
            }
            body
        }
        AiProvider::Anthropic => {
            let mut turns: Vec<Value> = vec![serde_json::json!({
                "role": "user",
                "content": opening_turn
            })];
            turns.extend(messages.iter().cloned());
            let mut system = serde_json::json!({ "type": "text", "text": prompt });
            // A cache breakpoint after the system prompt lets later rounds read
            // the (large) diff from cache instead of re-billing it as fresh
            // input. It is not free — a write costs more than a plain read — so
            // it is only worth taking where later rounds are possible at all,
            // and where the prompt is long enough to clear a model's minimum
            // cacheable prefix. Below that the breakpoint is ignored silently.
            if tools.is_some() && prompt.len() >= MIN_CACHEABLE_PROMPT_BYTES {
                system["cache_control"] = serde_json::json!({ "type": "ephemeral" });
            }
            let mut body = serde_json::json!({
                "model": model,
                "max_tokens": if claude_reasons(model) {
                    max_tokens.max(REASONING_OUTPUT_TOKENS)
                } else {
                    max_tokens
                },
                "system": [system],
                "messages": turns,
            });
            if claude_accepts_temperature(model) {
                body["temperature"] = serde_json::json!(temperature.min(ANTHROPIC_MAX_TEMPERATURE));
            }
            if let Some(tools) = tools {
                body["tools"] = tools.clone();
                // Left unset while tools are allowed: `auto` is already the
                // default, and every byte in the prefix is cached.
                if tool_use == ToolUse::Withheld {
                    body["tool_choice"] = serde_json::json!({ "type": "none" });
                }
            }
            body
        }
        _ => {
            let mut turns: Vec<Value> = vec![
                serde_json::json!({ "role": "system", "content": prompt }),
                serde_json::json!({ "role": "user", "content": opening_turn }),
            ];
            turns.extend(messages.iter().cloned());
            let mut body = serde_json::json!({
                "model": model,
                "messages": turns,
            });
            // OpenAI's own models take the limit under a newer name, which
            // most servers that speak its protocol do not know.
            if provider == AiProvider::OpenAi && !custom_endpoint {
                if openai_answers_directly(model) {
                    body["temperature"] = serde_json::json!(temperature);
                    body["max_completion_tokens"] = serde_json::json!(max_tokens);
                } else {
                    body["max_completion_tokens"] =
                        serde_json::json!(max_tokens.max(REASONING_OUTPUT_TOKENS));
                }
            } else {
                body["temperature"] = serde_json::json!(temperature);
                body["max_tokens"] = serde_json::json!(max_tokens);
            }
            if let Some(tools) = tools {
                body["tools"] = tools.clone();
                body["tool_choice"] = match tool_use {
                    ToolUse::Allowed => serde_json::json!("auto"),
                    ToolUse::Withheld => serde_json::json!("none"),
                };
            }
            body
        }
    }
}

/// The conversation turns carried by a request body, for tests and for the
/// non-empty-first-turn invariant.
#[cfg(test)]
pub(crate) fn body_turns(provider: AiProvider, body: &Value) -> Vec<Value> {
    let key = match provider {
        AiProvider::Gemini => "contents",
        _ => "messages",
    };
    body[key].as_array().cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_tools() -> Value {
        serde_json::json!([{ "name": "get_diff" }])
    }

    const OPENING: &str = "Generate a commit message for these changes.";
    const MAX_TOKENS: u32 = 4096;

    /// The body for `prompt` with the default temperature and output limit.
    fn build_request_body(
        provider: AiProvider,
        model: &str,
        prompt: &str,
        tools: Option<&Value>,
        tool_use: ToolUse,
        messages: &[Value],
    ) -> Value {
        super::build_request_body(
            provider,
            &RequestShape {
                model,
                prompt,
                opening_turn: OPENING,
                temperature: 0.3,
                max_tokens: MAX_TOKENS,
                custom_endpoint: false,
            },
            tools,
            tool_use,
            messages,
        )
    }

    fn endpoint(base_url: &str) -> AiEndpoint {
        AiEndpoint {
            base_url: base_url.to_string(),
            allow_insecure_http: false,
        }
    }

    // The endpoint functions with a base URL and no private-network opt-in,
    // which is what every test below that does not say otherwise is about.

    fn openai_compat_endpoint(
        provider: AiProvider,
        base_url: &str,
        attribution: bool,
    ) -> OpenAiCompatEndpoint {
        super::openai_compat_endpoint(provider, &endpoint(base_url), attribution)
    }

    fn openai_compat_models_url(provider: AiProvider, base_url: &str) -> Option<String> {
        super::openai_compat_models_url(provider, &endpoint(base_url))
    }

    fn effective_host(provider: AiProvider, base_url: &str) -> String {
        super::effective_host(provider, &endpoint(base_url))
    }

    fn requires_api_key(provider: AiProvider, base_url: &str) -> bool {
        super::requires_api_key(provider, &endpoint(base_url))
    }

    fn validate_base_url(value: &str) -> Result<(), BaseUrlError> {
        super::validate_base_url(value, false)
    }

    // ── private networks and the local provider ───────────────────

    #[test]
    fn plain_http_to_a_private_network_needs_the_opt_in() {
        for url in [
            "http://192.168.1.20:11434/v1",
            "http://10.0.0.5/v1",
            "http://172.16.4.2:8080/v1",
            "http://gpu-box.local:1234/v1",
        ] {
            assert_eq!(
                validate_base_url(url),
                Err(BaseUrlError::PrivateHttpNotAllowed),
                "{url}"
            );
            assert_eq!(super::validate_base_url(url, true), Ok(()), "{url}");
        }
    }

    /// The opt-in is for the user's own network, never the internet.
    #[test]
    fn the_opt_in_never_admits_a_public_host() {
        for url in [
            "http://gw.example.com/v1",
            "http://8.8.8.8/v1",
            "http://172.32.0.1/v1",
            "http://.local/v1",
        ] {
            assert_ne!(super::validate_base_url(url, true), Ok(()), "{url}");
        }
    }

    #[test]
    fn a_private_endpoint_without_the_opt_in_never_becomes_live() {
        let url = "http://192.168.1.20:11434/v1";
        assert_eq!(
            openai_compat_endpoint(AiProvider::OpenAi, url, true).url,
            "https://api.openai.com/v1/chat/completions"
        );
        let allowed = AiEndpoint {
            base_url: url.into(),
            allow_insecure_http: true,
        };
        assert_eq!(
            super::openai_compat_endpoint(AiProvider::OpenAi, &allowed, true).url,
            "http://192.168.1.20:11434/v1/chat/completions"
        );
    }

    #[test]
    fn the_local_provider_defaults_to_ollama_and_needs_no_key() {
        assert_eq!(
            openai_compat_endpoint(AiProvider::Local, "", false).url,
            "http://localhost:11434/v1/chat/completions"
        );
        assert_eq!(
            openai_compat_models_url(AiProvider::Local, ""),
            Some("http://localhost:11434/v1/models".to_string())
        );
        assert!(!requires_api_key(AiProvider::Local, ""));
        assert_eq!(
            openai_compat_endpoint(AiProvider::Local, "http://localhost:1234/v1", false).url,
            "http://localhost:1234/v1/chat/completions"
        );
    }

    #[test]
    fn every_local_preset_is_a_valid_loopback_url() {
        for preset in LOCAL_PRESETS {
            assert_eq!(
                validate_base_url(preset.base_url),
                Ok(()),
                "{}",
                preset.name
            );
        }
    }

    #[test]
    fn the_configured_temperature_and_output_limit_reach_every_provider() {
        let shape = RequestShape {
            model: "gpt-4.1-mini",
            prompt: "P",
            opening_turn: OPENING,
            temperature: 0.9,
            max_tokens: 1234,
            custom_endpoint: false,
        };
        let openai =
            super::build_request_body(AiProvider::OpenAi, &shape, None, ToolUse::Allowed, &[]);
        assert_eq!(openai["max_completion_tokens"], 1234);
        assert!((openai["temperature"].as_f64().unwrap() - 0.9).abs() < 1e-6);
        let deepseek =
            super::build_request_body(AiProvider::DeepSeek, &shape, None, ToolUse::Allowed, &[]);
        assert_eq!(deepseek["max_tokens"], 1234);
        assert!((deepseek["temperature"].as_f64().unwrap() - 0.9).abs() < 1e-6);
        let gemini =
            super::build_request_body(AiProvider::Gemini, &shape, None, ToolUse::Allowed, &[]);
        assert_eq!(gemini["generationConfig"]["maxOutputTokens"], 1234);

        let hot = RequestShape {
            model: "claude-haiku-4-5",
            temperature: 1.6,
            ..shape
        };
        let anthropic =
            super::build_request_body(AiProvider::Anthropic, &hot, None, ToolUse::Allowed, &[]);
        assert_eq!(anthropic["temperature"], 1.0, "Anthropic's range ends at 1");
        assert_eq!(anthropic["max_tokens"], 1234);
    }

    /// Claude models after 4.6 answer a request that sets a temperature with
    /// a 400, and from 5 on spend the output limit on thinking first.
    #[test]
    fn a_claude_request_carries_only_what_its_model_accepts() {
        let body = |model: &str| {
            build_request_body(
                AiProvider::Anthropic,
                model,
                "P",
                None,
                ToolUse::Allowed,
                &[],
            )
        };
        for model in [
            "claude-haiku-4-5",
            "claude-haiku-4-5-20251001",
            "claude-sonnet-4-6",
            "claude-opus-4-6",
            "claude-3-5-sonnet-20241022",
            "claude-3-opus-20240229",
        ] {
            assert!(body(model)["temperature"].is_number(), "{model}");
            assert_eq!(body(model)["max_tokens"], MAX_TOKENS, "{model}");
        }
        for model in ["claude-opus-4-7", "claude-opus-4-8"] {
            assert!(body(model).get("temperature").is_none(), "{model}");
            assert_eq!(body(model)["max_tokens"], MAX_TOKENS, "{model}");
        }
        for model in ["claude-sonnet-5", "claude-haiku-5-5", "claude-opus-5-6"] {
            assert!(body(model).get("temperature").is_none(), "{model}");
            assert_eq!(body(model)["max_tokens"], 16_000, "{model}");
        }
        assert!(
            body("claude-unheard-of").get("temperature").is_none(),
            "leaving it out is accepted by every model"
        );
    }

    #[test]
    fn a_larger_output_limit_than_the_floor_is_kept() {
        let shape = RequestShape {
            model: "claude-opus-5-6",
            prompt: "P",
            opening_turn: OPENING,
            temperature: 0.3,
            max_tokens: 32_000,
            custom_endpoint: false,
        };
        let body =
            super::build_request_body(AiProvider::Anthropic, &shape, None, ToolUse::Allowed, &[]);
        assert_eq!(body["max_tokens"], 32_000);
    }

    #[test]
    fn a_rejected_parameter_is_left_out_of_the_next_try() {
        let body = serde_json::json!({ "model": "m", "temperature": 0.3, "max_tokens": 4096 });
        assert_eq!(
            body_without_rejected_parameter(
                &body,
                "Unsupported value: 'temperature' does not support 0.3 with this model."
            ),
            Some(serde_json::json!({ "model": "m", "max_tokens": 4096 }))
        );
        assert_eq!(
            body_without_rejected_parameter(
                &body,
                "Unsupported parameter: 'max_tokens' is not supported with this model. Use \
                 'max_completion_tokens' instead."
            ),
            Some(serde_json::json!({
                "model": "m", "temperature": 0.3, "max_completion_tokens": 4096
            }))
        );
        assert_eq!(
            body_without_rejected_parameter(&body, "messages: at least one is required"),
            None
        );
        let without = serde_json::json!({ "model": "m", "max_completion_tokens": 4096 });
        assert_eq!(
            body_without_rejected_parameter(&without, "temperature"),
            None,
            "the same request is never sent twice"
        );
    }

    #[test]
    fn the_opening_turn_is_the_tasks_own() {
        let shape = RequestShape {
            model: "m",
            prompt: "P",
            opening_turn: "Write the pull request title and description.",
            temperature: 0.3,
            max_tokens: 100,
            custom_endpoint: false,
        };
        let body =
            super::build_request_body(AiProvider::OpenAi, &shape, None, ToolUse::Allowed, &[]);
        assert_eq!(
            body["messages"][1]["content"],
            "Write the pull request title and description."
        );
    }

    // ── the C1 regression test ────────────────────────────────────

    /// Anthropic's Messages API rejects `messages: []` with a 400. The tool
    /// loop shipped exactly that on its first iteration, so the provider had
    /// never worked for anyone. Assert it for every provider, not just the one
    /// that was broken.
    #[test]
    fn every_provider_sends_a_non_empty_first_turn() {
        for provider in AiProvider::ALL {
            let body = build_request_body(
                *provider,
                provider.default_model(),
                "PROMPT",
                Some(&all_tools()),
                ToolUse::Allowed,
                &[],
            );
            let turns = body_turns(*provider, &body);
            assert!(
                !turns.is_empty(),
                "{} sends an empty conversation on iteration 1",
                provider.id()
            );
        }
    }

    #[test]
    fn anthropic_carries_the_prompt_in_system_not_in_the_user_turn() {
        let body = build_request_body(
            AiProvider::Anthropic,
            "m",
            "PROMPT",
            None,
            ToolUse::Allowed,
            &[],
        );
        assert_eq!(body["system"][0]["text"], "PROMPT");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], OPENING);
    }

    /// A cache write costs more than a plain read, so it only pays where later
    /// rounds can read it back and where the prompt clears the model's minimum
    /// cacheable prefix. A short one-round-trip prompt used to pay the
    /// surcharge for an entry nothing ever read.
    #[test]
    fn anthropic_caches_the_prompt_only_when_a_later_round_could_read_it() {
        let long = "x".repeat(MIN_CACHEABLE_PROMPT_BYTES);
        let cached = build_request_body(
            AiProvider::Anthropic,
            "m",
            &long,
            Some(&all_tools()),
            ToolUse::Allowed,
            &[],
        );
        assert_eq!(cached["system"][0]["cache_control"]["type"], "ephemeral");

        for (label, prompt, tools) in [
            ("no tools means no second round", long.as_str(), None),
            ("too short to cache", "PROMPT", Some(&all_tools())),
        ] {
            let body = build_request_body(
                AiProvider::Anthropic,
                "m",
                prompt,
                tools,
                ToolUse::Allowed,
                &[],
            );
            assert_eq!(body["system"][0]["text"], prompt);
            assert!(
                body["system"][0].get("cache_control").is_none(),
                "{label}: paid for a cache entry nothing reads"
            );
        }
    }

    // ── withholding tools on the final round ──────────────────────

    /// The last round has to be one the model can only answer. Dropping the
    /// `tools` field instead is a 400 on Anthropic once the conversation
    /// contains tool calls, so the definitions stay and the call is refused.
    #[test]
    fn the_final_round_withholds_tools_without_undeclaring_them() {
        for provider in AiProvider::ALL {
            let body = build_request_body(
                *provider,
                provider.default_model(),
                "PROMPT",
                Some(&all_tools()),
                ToolUse::Withheld,
                &[],
            );
            assert!(
                body.get("tools").is_some(),
                "{} undeclared its tools mid-conversation",
                provider.id()
            );
        }
    }

    #[test]
    fn each_provider_withholds_tools_in_its_own_dialect() {
        let openai = build_request_body(
            AiProvider::OpenAi,
            "m",
            "P",
            Some(&all_tools()),
            ToolUse::Withheld,
            &[],
        );
        assert_eq!(openai["tool_choice"], "none");

        let anthropic = build_request_body(
            AiProvider::Anthropic,
            "m",
            "P",
            Some(&all_tools()),
            ToolUse::Withheld,
            &[],
        );
        assert_eq!(anthropic["tool_choice"]["type"], "none");

        let gemini = build_request_body(
            AiProvider::Gemini,
            "m",
            "P",
            Some(&all_tools()),
            ToolUse::Withheld,
            &[],
        );
        assert_eq!(
            gemini["toolConfig"]["functionCallingConfig"]["mode"],
            "NONE"
        );
    }

    /// Withholding is expressed through `tool_choice`, so with tools off there
    /// is nothing to withhold and nothing to say.
    #[test]
    fn withholding_says_nothing_when_tools_were_never_offered() {
        for provider in AiProvider::ALL {
            let body = build_request_body(*provider, "m", "P", None, ToolUse::Withheld, &[]);
            assert!(body.get("tool_choice").is_none(), "{}", provider.id());
            assert!(body.get("toolConfig").is_none(), "{}", provider.id());
        }
    }

    #[test]
    fn openai_compatible_seeds_a_system_and_a_user_turn() {
        for provider in [
            AiProvider::OpenAi,
            AiProvider::DeepSeek,
            AiProvider::OpenRouter,
        ] {
            let body = build_request_body(provider, "m", "PROMPT", None, ToolUse::Allowed, &[]);
            assert_eq!(body["messages"][0]["role"], "system");
            assert_eq!(body["messages"][0]["content"], "PROMPT");
            assert_eq!(body["messages"][1]["role"], "user");
        }
    }

    #[test]
    fn gemini_seeds_contents_with_the_prompt() {
        let body = build_request_body(
            AiProvider::Gemini,
            "m",
            "PROMPT",
            None,
            ToolUse::Allowed,
            &[],
        );
        assert_eq!(body["contents"][0]["parts"][0]["text"], "PROMPT");
        assert_eq!(body["contents"][0]["role"], "user");
    }

    #[test]
    fn history_is_appended_after_the_seeded_turns() {
        let history = vec![serde_json::json!({ "role": "assistant", "content": "hi" })];
        let body = build_request_body(
            AiProvider::OpenAi,
            "m",
            "PROMPT",
            None,
            ToolUse::Allowed,
            &history,
        );
        let turns = body_turns(AiProvider::OpenAi, &body);
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[2]["content"], "hi");
    }

    #[test]
    fn tools_are_omitted_entirely_when_not_requested() {
        for provider in AiProvider::ALL {
            let body = build_request_body(*provider, "m", "PROMPT", None, ToolUse::Allowed, &[]);
            assert!(
                body.get("tools").is_none(),
                "{} sent a tools field with tools disabled",
                provider.id()
            );
        }
    }

    #[test]
    fn openai_compatible_sets_tool_choice_only_alongside_tools() {
        let with = build_request_body(
            AiProvider::OpenAi,
            "m",
            "P",
            Some(&all_tools()),
            ToolUse::Allowed,
            &[],
        );
        assert_eq!(with["tool_choice"], "auto");
        let without = build_request_body(AiProvider::OpenAi, "m", "P", None, ToolUse::Allowed, &[]);
        assert!(without.get("tool_choice").is_none());
    }

    /// OpenAI's reasoning models reject `max_tokens` and any temperature but
    /// their default.
    #[test]
    fn openais_reasoning_models_get_the_parameters_they_accept() {
        let body = build_request_body(
            AiProvider::OpenAi,
            "gpt-5.6-luna",
            "P",
            None,
            ToolUse::Allowed,
            &[],
        );
        assert_eq!(body["max_completion_tokens"], 16_000);
        assert!(body.get("max_tokens").is_none());
        assert!(body.get("temperature").is_none());
    }

    /// Servers that speak OpenAI's protocol know the parameters it started
    /// with; few know the newer name for the limit.
    #[test]
    fn other_openai_compatible_servers_get_max_tokens() {
        for provider in [
            AiProvider::DeepSeek,
            AiProvider::OpenRouter,
            AiProvider::AiApiNetwork,
            AiProvider::Local,
        ] {
            let body = build_request_body(provider, "m", "P", None, ToolUse::Allowed, &[]);
            assert_eq!(body["max_tokens"], MAX_TOKENS, "{provider:?}");
            assert!(body["temperature"].is_number(), "{provider:?}");
            assert!(body.get("max_completion_tokens").is_none(), "{provider:?}");
        }
        let gateway = RequestShape {
            model: "gpt-5.6-luna",
            prompt: "P",
            opening_turn: OPENING,
            temperature: 0.3,
            max_tokens: MAX_TOKENS,
            custom_endpoint: true,
        };
        let body =
            super::build_request_body(AiProvider::OpenAi, &gateway, None, ToolUse::Allowed, &[]);
        assert_eq!(body["max_tokens"], MAX_TOKENS);
        assert!(body.get("max_completion_tokens").is_none());
    }

    // ── endpoints ─────────────────────────────────────────────────

    #[test]
    fn each_openai_compatible_provider_gets_its_own_url() {
        assert_eq!(
            openai_compat_endpoint(AiProvider::OpenAi, "", true).url,
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            openai_compat_endpoint(AiProvider::DeepSeek, "", true).url,
            "https://api.deepseek.com/chat/completions"
        );
        assert_eq!(
            openai_compat_endpoint(AiProvider::OpenRouter, "", true).url,
            "https://openrouter.ai/api/v1/chat/completions"
        );
        assert_eq!(
            openai_compat_endpoint(AiProvider::AiApiNetwork, "", true).url,
            "https://api.aiapi.network/v1/chat/completions"
        );
    }

    #[test]
    fn attribution_headers_are_openrouter_only_and_opt_out_able() {
        let on = openai_compat_endpoint(AiProvider::OpenRouter, "", true);
        assert_eq!(on.extra_headers.len(), 2);
        assert!(on.extra_headers.iter().any(|(k, _)| *k == "HTTP-Referer"));
        assert!(on.extra_headers.iter().any(|(k, _)| *k == "X-Title"));

        let off = openai_compat_endpoint(AiProvider::OpenRouter, "", false);
        assert!(off.extra_headers.is_empty());

        for provider in [AiProvider::OpenAi, AiProvider::AiApiNetwork] {
            let other = openai_compat_endpoint(provider, "", true);
            assert!(other.extra_headers.is_empty(), "{provider:?}");
        }
    }

    #[test]
    fn base_url_override_applies_only_to_the_openai_compatible_family() {
        let overridden =
            openai_compat_endpoint(AiProvider::OpenAi, "https://gw.example.com/v1", true);
        assert_eq!(overridden.url, "https://gw.example.com/v1/chat/completions");

        // Gemini and Anthropic never route through here, and asking for the
        // compat endpoint for them must not adopt the override.
        let gemini = openai_compat_endpoint(AiProvider::Gemini, "https://gw.example.com/v1", true);
        assert_eq!(gemini.url, "https://api.openai.com/v1/chat/completions");
    }

    #[test]
    fn base_url_override_tolerates_a_pasted_full_endpoint_and_trailing_slash() {
        for input in [
            "https://gw.example.com/v1",
            "https://gw.example.com/v1/",
            "https://gw.example.com/v1/chat/completions",
        ] {
            assert_eq!(
                openai_compat_endpoint(AiProvider::OpenAi, input, true).url,
                "https://gw.example.com/v1/chat/completions",
                "input {input}"
            );
        }
    }

    #[test]
    fn gemini_url_carries_no_key_query_parameter() {
        let url = gemini_endpoint("gemini-3.1-flash-lite");
        assert!(!url.contains("key="));
        assert!(url.ends_with(":generateContent"));
    }

    // ── base url validation ───────────────────────────────────────

    #[test]
    fn an_empty_override_is_valid_and_means_use_the_built_in_url() {
        assert_eq!(validate_base_url(""), Ok(()));
        assert_eq!(validate_base_url("   "), Ok(()));
    }

    #[test]
    fn https_is_required_except_on_loopback() {
        assert_eq!(validate_base_url("https://gw.example.com/v1"), Ok(()));
        assert_eq!(validate_base_url("http://localhost:11434/v1"), Ok(()));
        assert_eq!(validate_base_url("http://127.0.0.1:11434/v1"), Ok(()));
        assert_eq!(
            validate_base_url("http://gw.example.com/v1"),
            Err(BaseUrlError::InsecureScheme)
        );
    }

    /// `[::1]` is the address an IPv6-only Ollama binds to. Splitting the
    /// authority at the first colon yields `"["`, which used to fail every
    /// loopback comparison and reject a valid local gateway as insecure.
    #[test]
    fn a_bracketed_ipv6_loopback_counts_as_local() {
        assert_eq!(validate_base_url("http://[::1]:11434/v1"), Ok(()));
        assert_eq!(validate_base_url("http://[::1]/v1"), Ok(()));
        assert_eq!(
            validate_base_url("http://[2001:db8::1]:11434/v1"),
            Err(BaseUrlError::InsecureScheme)
        );
    }

    /// The authority before an `@` is userinfo, so the real host is whatever
    /// follows it. Reading `localhost` out of the front of one would have let
    /// the loopback exemption send an API key to a remote host in plaintext.
    #[test]
    fn userinfo_cannot_disguise_a_remote_host_as_loopback() {
        assert_eq!(
            validate_base_url("http://localhost:80@evil.example/v1"),
            Err(BaseUrlError::HasUserinfo)
        );
        assert_eq!(
            validate_base_url("https://user:pass@gw.example.com/v1"),
            Err(BaseUrlError::HasUserinfo)
        );
        assert_eq!(
            effective_host(AiProvider::OpenAi, "http://localhost:80@evil.example/v1"),
            "api.openai.com"
        );
    }

    #[test]
    fn a_query_string_or_fragment_is_rejected() {
        assert_eq!(
            validate_base_url("https://gw.example.com/v1?key=abc"),
            Err(BaseUrlError::HasQueryOrFragment)
        );
        assert_eq!(
            validate_base_url("https://gw.example.com/v1#x"),
            Err(BaseUrlError::HasQueryOrFragment)
        );
    }

    #[test]
    fn a_bare_host_or_unknown_scheme_is_rejected() {
        assert_eq!(
            validate_base_url("gw.example.com"),
            Err(BaseUrlError::NotAUrl)
        );
        assert_eq!(
            validate_base_url("ftp://gw.example.com"),
            Err(BaseUrlError::NotAUrl)
        );
        assert_eq!(validate_base_url("https://"), Err(BaseUrlError::NotAUrl));
    }

    /// The catalogue used to be fetched from the official host regardless of
    /// the override, sending a gateway-only key to OpenAI and reporting a
    /// working configuration as unreachable.
    #[test]
    fn the_model_list_follows_the_gateway_the_chat_endpoint_uses() {
        assert_eq!(
            openai_compat_models_url(AiProvider::OpenAi, "https://gw.example.com/v1"),
            Some("https://gw.example.com/v1/models".to_string())
        );
        // A pasted chat endpoint is trimmed the same way the chat URL is.
        assert_eq!(
            openai_compat_models_url(
                AiProvider::OpenRouter,
                "https://gw.example.com/v1/chat/completions"
            ),
            Some("https://gw.example.com/v1/models".to_string())
        );
        // No override, or a provider that does not honour one, keeps the
        // built-in catalogue URL.
        assert_eq!(openai_compat_models_url(AiProvider::OpenAi, ""), None);
        assert_eq!(
            openai_compat_models_url(AiProvider::Gemini, "https://gw.example.com/v1"),
            None
        );
    }

    /// Nothing that Settings would refuse may reach a request by another
    /// route: the field is not the only way a value lands in `settings.json`.
    #[test]
    fn an_invalid_override_falls_back_to_the_built_in_endpoint() {
        for invalid in [
            "http://gateway.example.com/v1",
            "gateway.example.com",
            "ftp://gateway.example.com/v1",
            "https://gateway.example.com/v1?key=abc",
        ] {
            assert_eq!(
                openai_compat_endpoint(AiProvider::OpenAi, invalid, true).url,
                "https://api.openai.com/v1/chat/completions",
                "input {invalid}"
            );
            assert_eq!(
                openai_compat_models_url(AiProvider::OpenAi, invalid),
                None,
                "input {invalid}"
            );
            assert_eq!(
                effective_host(AiProvider::OpenAi, invalid),
                "api.openai.com",
                "input {invalid}"
            );
        }
    }

    #[test]
    fn only_a_custom_endpoint_may_be_keyless() {
        assert!(requires_api_key(AiProvider::OpenAi, ""));
        assert!(!requires_api_key(
            AiProvider::OpenAi,
            "http://localhost:11434/v1"
        ));
        // Gemini and Anthropic never honour an override, so nothing about one
        // can excuse them from needing a key.
        assert!(requires_api_key(
            AiProvider::Gemini,
            "http://localhost:11434/v1"
        ));
        // Nor can a rejected override, which never becomes a live endpoint.
        assert!(requires_api_key(
            AiProvider::OpenAi,
            "http://gateway.example.com/v1"
        ));
    }

    #[test]
    fn effective_host_names_where_the_key_is_actually_sent() {
        assert_eq!(effective_host(AiProvider::OpenAi, ""), "api.openai.com");
        assert_eq!(
            effective_host(AiProvider::OpenAi, "https://gw.example.com/v1"),
            "gw.example.com"
        );
        // An override cannot redirect a provider that does not honour it, and
        // the warning must not claim otherwise.
        assert_eq!(
            effective_host(AiProvider::Gemini, "https://gw.example.com/v1"),
            "generativelanguage.googleapis.com"
        );
    }
}
