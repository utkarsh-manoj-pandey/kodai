//! OpenAI-compatible HTTP + SSE streaming provider.
//!
//! Works with Ollama, LM Studio, llama.cpp server, vLLM, OpenRouter, OpenAI, etc.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use tracing::warn;

use crate::sse::{SseFrame, SseParser, Utf8ChunkDecoder};
use crate::types::{
    CapabilityProfile, CompletionRequest, Grammar, HealthStatus, Message, ProviderError, Role,
    StreamEvent, TokenCount, ToolCallDelta, ToolSpec, Usage,
};
use crate::{estimate_tokens, CompletionStream, LlmProvider};

/// Maximum wait honored from a server-supplied `Retry-After` header (seconds).
const MAX_RETRY_AFTER_SECS: u64 = 60;

/// Maximum exponential backoff delay (seconds).
const MAX_BACKOFF_SECS: u64 = 30;

/// Maximum bytes read from an HTTP error response body (64 KiB).
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Maximum timeout applied to `health()` probes.
const MAX_HEALTH_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounded channel capacity for streaming events.
const STREAM_CHANNEL_CAPACITY: usize = 64;

/// Configuration for [`OpenAiCompatProvider`].
#[derive(Clone)]
pub struct OpenAiCompatConfig {
    /// Provider ID (e.g. `"local"` or `"cloud-strong"`).
    pub id: String,
    /// Base URL (e.g. `"http://127.0.0.1:11434/v1"`).
    pub base_url: String,
    /// Optional Bearer API key.
    pub api_key: Option<String>,
    /// Model name.
    pub model: String,
    /// Static capability profile.
    pub capabilities: CapabilityProfile,
    /// Overall HTTP connect/response-start timeout.
    pub request_timeout: Duration,
    /// Idle timeout between SSE chunks.
    pub idle_stream_timeout: Duration,
    /// Maximum retry attempts on 429/5xx/network errors.
    pub max_retries: u32,
    /// Base backoff delay for retries.
    pub base_backoff: Duration,
    /// Whether to include `stream_options: {"include_usage": true}` on streaming requests.
    /// If enabled and the server returns HTTP 400 mentioning `stream_options`, the request
    /// is retried once without it.
    pub include_usage_stream_option: bool,
}

impl fmt::Debug for OpenAiCompatConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let safe_base_url = reqwest::Url::parse(&self.base_url)
            .map(|u| sanitize_url_for_display(&u))
            .unwrap_or_else(|_| strip_query_and_fragment(&self.base_url).to_string());
        f.debug_struct("OpenAiCompatConfig")
            .field("id", &self.id)
            .field("base_url", &safe_base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("model", &self.model)
            .field("capabilities", &self.capabilities)
            .field("request_timeout", &self.request_timeout)
            .field("idle_stream_timeout", &self.idle_stream_timeout)
            .field("max_retries", &self.max_retries)
            .field("base_backoff", &self.base_backoff)
            .field(
                "include_usage_stream_option",
                &self.include_usage_stream_option,
            )
            .finish()
    }
}

impl Default for OpenAiCompatConfig {
    fn default() -> Self {
        let base_url = "http://127.0.0.1:11434/v1".to_string();
        let model = "qwen2.5-coder:7b".to_string();
        let is_local = is_loopback_url(&base_url);
        Self {
            id: "openai-compat".to_string(),
            base_url,
            api_key: None,
            model: model.clone(),
            capabilities: CapabilityProfile {
                is_local,
                model,
                ..CapabilityProfile::default()
            },
            request_timeout: Duration::from_secs(30),
            idle_stream_timeout: Duration::from_secs(60),
            max_retries: 3,
            base_backoff: Duration::from_millis(250),
            include_usage_stream_option: true,
        }
    }
}

/// OpenAI Chat Completions (`/chat/completions`) streaming provider.
#[derive(Clone)]
pub struct OpenAiCompatProvider {
    cfg: OpenAiCompatConfig,
    client: reqwest::Client,
    chat_url: reqwest::Url,
    models_url: reqwest::Url,
    auth_header: Option<HeaderValue>,
}

impl fmt::Debug for OpenAiCompatProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatProvider")
            .field("cfg", &self.cfg)
            .field("client", &self.client)
            .field("chat_url", &sanitize_url_for_display(&self.chat_url))
            .field("models_url", &sanitize_url_for_display(&self.models_url))
            .field(
                "auth_header",
                &self.auth_header.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl OpenAiCompatProvider {
    /// Construct a new [`OpenAiCompatProvider`].
    pub fn new(cfg: OpenAiCompatConfig) -> Result<Self, ProviderError> {
        let parsed_base =
            reqwest::Url::parse(&cfg.base_url).map_err(|e| ProviderError::BadRequest {
                message: format!(
                    "invalid base_url '{}': {e}",
                    strip_query_and_fragment(&cfg.base_url)
                ),
            })?;

        if !matches!(parsed_base.scheme(), "http" | "https") {
            return Err(ProviderError::BadRequest {
                message: format!(
                    "unsupported base_url scheme '{}': expected http or https",
                    parsed_base.scheme()
                ),
            });
        }
        if parsed_base.cannot_be_a_base() || parsed_base.host_str().is_none() {
            return Err(ProviderError::BadRequest {
                message: format!(
                    "base_url '{}' must contain a valid host",
                    sanitize_url_for_display(&parsed_base)
                ),
            });
        }

        let loopback = is_loopback_url(&cfg.base_url);
        if cfg.api_key.is_some() && !loopback && parsed_base.scheme() != "https" {
            return Err(ProviderError::BadRequest {
                message: format!(
                    "refusing to send api_key over insecure '{}' to non-loopback endpoint '{}': use https://",
                    parsed_base.scheme(),
                    sanitize_url_for_display(&parsed_base)
                ),
            });
        }

        let auth_header = match &cfg.api_key {
            Some(key) => {
                let mut hv = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|e| {
                    ProviderError::BadRequest {
                        message: format!("invalid api_key header value: {e}"),
                    }
                })?;
                hv.set_sensitive(true);
                Some(hv)
            }
            None => None,
        };

        let chat_url = append_path_segments(&parsed_base, &["chat", "completions"])?;
        let models_url = append_path_segments(&parsed_base, &["models"])?;

        let mut builder = reqwest::Client::builder()
            .connect_timeout(cfg.request_timeout)
            .redirect(reqwest::redirect::Policy::none());
        if loopback {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|e| ProviderError::Network {
            message: format!("failed to build HTTP client: {}", e.without_url()),
        })?;

        Ok(Self {
            cfg,
            client,
            chat_url,
            models_url,
            auth_header,
        })
    }

    fn chat_url(&self) -> &reqwest::Url {
        &self.chat_url
    }

    fn models_url(&self) -> &reqwest::Url {
        &self.models_url
    }

    async fn send_with_retries(
        &self,
        body: &ChatCompletionBody<'_>,
        req: &CompletionRequest,
    ) -> Result<reqwest::Response, ProviderError> {
        let mut attempt = 0_u32;
        loop {
            if req.cancellation.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }

            let mut http_req = self
                .client
                .post(self.chat_url().clone())
                .header(CONTENT_TYPE, "application/json")
                .json(body);

            if let Some(auth) = &self.auth_header {
                http_req = http_req.header(AUTHORIZATION, auth.clone());
            }

            let send_fut = timeout(self.cfg.request_timeout, http_req.send());
            let resp_res = tokio::select! {
                _ = req.cancellation.cancelled() => return Err(ProviderError::Cancelled),
                res = send_fut => res,
            };

            let resp = match resp_res {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => {
                    if is_retryable_reqwest_error(&e) && attempt < self.cfg.max_retries {
                        attempt = attempt.saturating_add(1);
                        self.backoff_sleep(attempt, None, &req.cancellation).await?;
                        continue;
                    }
                    return Err(ProviderError::Network {
                        message: redact_secrets(
                            &e.without_url().to_string(),
                            self.cfg.api_key.as_deref(),
                        ),
                    });
                }
                Err(_) => {
                    if attempt < self.cfg.max_retries {
                        attempt = attempt.saturating_add(1);
                        self.backoff_sleep(attempt, None, &req.cancellation).await?;
                        continue;
                    }
                    return Err(ProviderError::Network {
                        message: format!(
                            "request timed out after {}s",
                            self.cfg.request_timeout.as_secs()
                        ),
                    });
                }
            };

            let status = resp.status();
            if status.is_success() {
                return Ok(resp);
            }
            if status.is_redirection() {
                return Err(ProviderError::BadRequest {
                    message: format!(
                        "HTTP {status}: redirect refused (redirects are disabled to prevent SSRF and credential leaks)"
                    ),
                });
            }

            let retry_after = resp
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| parse_retry_after(s, SystemTime::now()));
            let err_body = read_capped_error_body(
                resp,
                MAX_ERROR_BODY_BYTES,
                self.cfg.request_timeout,
                self.cfg.api_key.as_deref(),
            )
            .await;

            if status.as_u16() == 401 || status.as_u16() == 403 {
                return Err(ProviderError::Auth { message: err_body });
            }
            if status.as_u16() == 429 {
                if attempt < self.cfg.max_retries {
                    attempt = attempt.saturating_add(1);
                    self.backoff_sleep(attempt, retry_after, &req.cancellation)
                        .await?;
                    continue;
                }
                return Err(ProviderError::RateLimit {
                    message: err_body,
                    retry_after_secs: retry_after,
                });
            }
            if is_retryable_server_status(status.as_u16()) {
                if attempt < self.cfg.max_retries {
                    attempt = attempt.saturating_add(1);
                    self.backoff_sleep(attempt, retry_after, &req.cancellation)
                        .await?;
                    continue;
                }
                return Err(ProviderError::Server {
                    message: format!("HTTP {status}: {err_body}"),
                });
            }
            if status.is_server_error() {
                return Err(ProviderError::Server {
                    message: format!("HTTP {status}: {err_body}"),
                });
            }

            return Err(ProviderError::BadRequest {
                message: format!("HTTP {status}: {err_body}"),
            });
        }
    }

    async fn backoff_sleep(
        &self,
        attempt: u32,
        retry_after_secs: Option<u64>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(), ProviderError> {
        let delay = compute_backoff_delay(self.cfg.base_backoff, attempt, retry_after_secs);

        tokio::select! {
            _ = cancel.cancelled() => Err(ProviderError::Cancelled),
            _ = sleep(delay) => Ok(()),
        }
    }
}

#[async_trait]
impl LlmProvider for OpenAiCompatProvider {
    fn id(&self) -> &str {
        &self.cfg.id
    }

    fn capabilities(&self) -> &CapabilityProfile {
        &self.cfg.capabilities
    }

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionStream, ProviderError> {
        let wire_messages: Vec<WireMessage> = req.messages.iter().map(WireMessage::from).collect();
        let wire_tools: Option<Vec<WireTool>> = req
            .tools
            .as_ref()
            .filter(|t| !t.is_empty())
            .map(|tools| tools.iter().map(WireTool::from).collect());

        let response_format = match &req.grammar {
            Some(Grammar::JsonSchema(schema_str)) => {
                let schema_val: serde_json::Value =
                    serde_json::from_str(schema_str).map_err(|e| ProviderError::BadRequest {
                        message: format!("invalid JSON schema grammar: {e}"),
                    })?;
                Some(serde_json::json!({
                    "type": "json_schema",
                    "json_schema": {
                        "name": "kodai_response",
                        "strict": true,
                        "schema": schema_val,
                    }
                }))
            }
            Some(Grammar::Gbnf(_)) => {
                return Err(ProviderError::BadRequest {
                    message: "GBNF grammar is not supported by OpenAiCompatProvider; use Grammar::JsonSchema or the local engine provider".to_string(),
                });
            }
            None => None,
        };

        let mut body = ChatCompletionBody {
            model: &self.cfg.model,
            messages: &wire_messages,
            tools: wire_tools.as_deref(),
            max_tokens: req.max_tokens,
            temperature: req.temperature,
            seed: req.seed,
            response_format,
            stream: true,
            stream_options: self
                .cfg
                .include_usage_stream_option
                .then_some(StreamOptions {
                    include_usage: true,
                }),
            stop: if req.stop.is_empty() {
                None
            } else {
                Some(&req.stop)
            },
        };

        let resp = match self.send_with_retries(&body, &req).await {
            Ok(r) => r,
            Err(ProviderError::BadRequest { message })
                if body.stream_options.is_some()
                    && message.starts_with("HTTP 400")
                    && message.to_ascii_lowercase().contains("stream_options") =>
            {
                body.stream_options = None;
                self.send_with_retries(&body, &req).await?
            }
            Err(e) => return Err(e),
        };
        let idle_timeout = self.cfg.idle_stream_timeout;
        let cancel = req.cancellation.clone();
        let api_key = self.cfg.api_key.clone();

        let (tx, rx) = mpsc::channel::<Result<StreamEvent, ProviderError>>(STREAM_CHANNEL_CAPACITY);

        tokio::spawn(async move {
            let mut byte_stream = resp.bytes_stream();
            let mut parser = SseParser::new();
            let mut utf8 = Utf8ChunkDecoder::new();
            let mut sent_done = false;
            let mut pending_done_reason: Option<String> = None;

            loop {
                let next_chunk = tokio::select! {
                    _ = tx.closed() => return,
                    _ = cancel.cancelled() => {
                        let _ = tx.send(Err(ProviderError::Cancelled)).await;
                        return;
                    }
                    chunk = timeout(idle_timeout, byte_stream.next()) => chunk,
                };

                let maybe_bytes = match next_chunk {
                    Ok(Some(Ok(b))) => b,
                    Ok(Some(Err(e))) => {
                        let _ = tx
                            .send(Err(ProviderError::Network {
                                message: redact_secrets(
                                    &e.without_url().to_string(),
                                    api_key.as_deref(),
                                ),
                            }))
                            .await;
                        return;
                    }
                    Ok(None) => break,
                    Err(_) => {
                        let _ = tx
                            .send(Err(ProviderError::Network {
                                message: format!("SSE stream idle for {}s", idle_timeout.as_secs()),
                            }))
                            .await;
                        return;
                    }
                };

                let text = utf8.push(&maybe_bytes);
                if text.is_empty() {
                    continue;
                }
                let frames = match parser.push_chunk(&text) {
                    Ok(f) => f,
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                };

                for frame in frames {
                    if handle_sse_frame(frame, &tx, &mut sent_done, &mut pending_done_reason).await
                    {
                        return;
                    }
                }
            }

            let tail_text = match utf8.try_finish() {
                Ok(t) => t,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };
            if !tail_text.is_empty() {
                let frames = match parser.push_chunk(&tail_text) {
                    Ok(f) => f,
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                };
                for frame in frames {
                    if handle_sse_frame(frame, &tx, &mut sent_done, &mut pending_done_reason).await
                    {
                        return;
                    }
                }
            }

            let final_frames = match parser.try_finish() {
                Ok(f) => f,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };
            for frame in final_frames {
                if handle_sse_frame(frame, &tx, &mut sent_done, &mut pending_done_reason).await {
                    return;
                }
            }

            if !sent_done {
                if let Some(reason) = pending_done_reason.take() {
                    let _ = tx.send(Ok(StreamEvent::Done { reason })).await;
                } else {
                    let _ = tx
                        .send(Err(ProviderError::Network {
                            message: "SSE stream ended unexpectedly before completion marker"
                                .to_string(),
                        }))
                        .await;
                }
            }
        });

        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }

    async fn count_tokens(&self, text: &str) -> Result<TokenCount, ProviderError> {
        Ok(estimate_tokens(text))
    }

    async fn health(&self) -> HealthStatus {
        let mut req = self.client.get(self.models_url().clone());
        if let Some(auth) = &self.auth_header {
            req = req.header(AUTHORIZATION, auth.clone());
        }
        let health_timeout = self.cfg.request_timeout.min(MAX_HEALTH_TIMEOUT);
        let display_chat = sanitize_url_for_display(self.chat_url());
        let display_models = sanitize_url_for_display(self.models_url());
        let display_base = display_chat
            .strip_suffix("/chat/completions")
            .unwrap_or(&display_models)
            .to_string();

        match timeout(health_timeout, req.send()).await {
            Ok(Ok(resp)) if resp.status().is_success() => HealthStatus::Healthy {
                detail: format!("{display_base} ({})", self.cfg.model),
            },
            Ok(Ok(resp)) => HealthStatus::Degraded {
                reason: format!("HTTP {} from {display_models}", resp.status()),
            },
            Ok(Err(e)) => HealthStatus::Unreachable {
                reason: format!(
                    "could not reach {display_base}: {}",
                    redact_secrets(&e.without_url().to_string(), self.cfg.api_key.as_deref())
                ),
            },
            Err(_) => HealthStatus::Unreachable {
                reason: format!("timeout reaching {display_base}"),
            },
        }
    }
}

/// Return `true` if `url` uses `http` or `https` and targets a loopback host.
///
/// Accepts `localhost` (with optional single trailing dot), IPv4 loopback
/// (`127.0.0.0/8`), IPv6 loopback (`::1`), and IPv4-mapped IPv6 loopback
/// (`::ffff:127.0.0.0/8`). Rejects non-HTTP(S) schemes and spoofed domains such
/// as `localhost.evil.com` or `127.0.0.10.evil.com`.
#[must_use]
pub fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    let domain = host_unbracketed
        .strip_suffix('.')
        .unwrap_or(host_unbracketed);
    if domain.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host_unbracketed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback(),
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
            }
        })
}

fn append_path_segments(
    base: &reqwest::Url,
    segments: &[&str],
) -> Result<reqwest::Url, ProviderError> {
    let mut url = base.clone();
    url.set_fragment(None);
    let trimmed = url.path().trim_end_matches('/').to_string();
    url.set_path(&trimmed);
    {
        let mut path_segs = url
            .path_segments_mut()
            .map_err(|()| ProviderError::BadRequest {
                message: "base_url cannot accept path segments".to_string(),
            })?;
        path_segs.pop_if_empty();
        for seg in segments {
            path_segs.push(seg);
        }
    }
    Ok(url)
}

fn sanitize_url_for_display(url: &reqwest::Url) -> String {
    let mut copy = url.clone();
    copy.set_query(None);
    copy.set_fragment(None);
    if !copy.username().is_empty() {
        let _ = copy.set_username("redacted");
    }
    if copy.password().is_some() {
        let _ = copy.set_password(None);
    }
    copy.to_string()
}

fn strip_query_and_fragment(raw: &str) -> &str {
    let end = raw.find(['?', '#']).unwrap_or(raw.len());
    &raw[..end]
}

fn is_retryable_server_status(code: u16) -> bool {
    matches!(code, 500 | 502 | 503 | 504)
}

fn is_retryable_reqwest_error(err: &reqwest::Error) -> bool {
    if err.is_builder() || err.is_redirect() || err.is_status() {
        return false;
    }
    if is_tls_or_header_error(err) {
        return false;
    }
    err.is_timeout() || err.is_connect() || err.is_body() || err.is_request()
}

fn is_tls_or_header_error(err: &reqwest::Error) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = cur {
        let lower = e.to_string().to_ascii_lowercase();
        if lower.contains("certificate")
            || lower.contains("unknown issuer")
            || lower.contains("rustls")
            || lower.contains("tls")
            || lower.contains("ssl")
            || lower.contains("invalid header")
            || lower.contains("invalid uri")
            || lower.contains("invalid method")
        {
            return true;
        }
        cur = e.source();
    }
    false
}

fn compute_backoff_delay(
    base_backoff: Duration,
    attempt: u32,
    retry_after_secs: Option<u64>,
) -> Duration {
    let max_delay = Duration::from_secs(MAX_BACKOFF_SECS);
    match retry_after_secs {
        Some(secs) => Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)),
        None => {
            let base_ms = u64::try_from(base_backoff.as_millis()).unwrap_or(u64::MAX);
            let exp = attempt.saturating_sub(1).min(10);
            let factor = 1_u64.checked_shl(exp).unwrap_or(u64::MAX);
            let exp_ms = base_ms.saturating_mul(factor);
            // Deterministic sub-50ms jitter derived from attempt count.
            let jitter_ms = u64::from(attempt.wrapping_mul(17) % 50);
            Duration::from_millis(exp_ms.saturating_add(jitter_ms)).min(max_delay)
        }
    }
}

async fn read_capped_error_body(
    resp: reqwest::Response,
    max_bytes: usize,
    read_timeout: Duration,
    api_key: Option<&str>,
) -> String {
    let mut buf = Vec::new();
    let mut truncated = false;

    let read_result = timeout(read_timeout, async {
        let mut stream = resp.bytes_stream();
        while let Some(item) = stream.next().await {
            let Ok(chunk) = item else {
                break;
            };
            let remaining = max_bytes.saturating_sub(buf.len());
            if remaining == 0 {
                truncated = true;
                break;
            }
            if chunk.len() > remaining {
                buf.extend_from_slice(&chunk[..remaining]);
                truncated = true;
                break;
            }
            buf.extend_from_slice(&chunk);
        }
    })
    .await;

    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str("... (truncated)");
    } else if read_result.is_err() {
        text.push_str("... (timed out reading error body)");
    }
    redact_secrets(&text, api_key)
}

fn redact_secrets(text: &str, api_key: Option<&str>) -> String {
    let step1 = match api_key {
        Some(key) if !key.is_empty() => text.replace(key, "[REDACTED]"),
        _ => text.to_string(),
    };
    let step2 = redact_bearer_tokens(&step1);
    redact_prefixed_keys(&step2)
}

fn redact_bearer_tokens(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let at_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if at_boundary && i + 7 <= bytes.len() && bytes[i..i + 7].eq_ignore_ascii_case(b"bearer ") {
            out.push_str(&text[i..i + 7]);
            i += 7;
            while i < bytes.len() && bytes[i] == b' ' {
                out.push(' ');
                i += 1;
            }
            let tok_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}')
            {
                i += 1;
            }
            let tok = &text[tok_start..i];
            if tok.is_empty() || tok.starts_with("[REDACTED]") {
                out.push_str(tok);
            } else {
                out.push_str("[REDACTED]");
            }
        } else if let Some(ch) = text[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn redact_prefixed_keys(text: &str) -> String {
    const PREFIXES: &[&str] = &["sk-", "AIza", "ghp_", "xoxb-"];
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let at_boundary = i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_');
        let matched = if at_boundary {
            PREFIXES.iter().copied().find(|p| text[i..].starts_with(p))
        } else {
            None
        };
        if let Some(prefix) = matched {
            let mut end = i + prefix.len();
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_' | b'.'))
            {
                end += 1;
            }
            let suffix_len = end - (i + prefix.len());
            if suffix_len >= 12 {
                out.push_str("[REDACTED]");
                i = end;
                continue;
            }
        }
        if let Some(ch) = text[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Parse an HTTP `Retry-After` header value as either delta-seconds or an HTTP-date
/// (IMF-fixdate, RFC 850, or ANSI C `asctime()`).
fn parse_retry_after(value: &str, now: SystemTime) -> Option<u64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs);
    }
    let target_unix = parse_http_date_unix(trimmed)?;
    let now_unix = now
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())?;
    if target_unix <= now_unix {
        Some(0)
    } else {
        u64::try_from(target_unix - now_unix).ok()
    }
}

fn parse_http_date_unix(s: &str) -> Option<i64> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    let (day, month, year, hms) = match parts.as_slice() {
        // IMF-fixdate: "Sun, 06 Nov 1994 08:49:37 GMT"
        [_dow, d, mon, y, hms, "GMT"] => (
            d.parse::<u32>().ok()?,
            parse_month(mon)?,
            y.parse::<i64>().ok()?,
            *hms,
        ),
        // RFC 850: "Sunday, 06-Nov-94 08:49:37 GMT"
        [_dow, date, hms, "GMT"] => {
            let mut segs = date.split('-');
            let d = segs.next()?.parse::<u32>().ok()?;
            let mon = parse_month(segs.next()?)?;
            let yy = segs.next()?.parse::<i64>().ok()?;
            if segs.next().is_some() || !(0..=99).contains(&yy) {
                return None;
            }
            let y = if yy >= 70 { 1900 + yy } else { 2000 + yy };
            (d, mon, y, *hms)
        }
        // asctime: "Sun Nov  6 08:49:37 1994"
        [_dow, mon, d, hms, y] => (
            d.parse::<u32>().ok()?,
            parse_month(mon)?,
            y.parse::<i64>().ok()?,
            *hms,
        ),
        _ => return None,
    };

    if !(1970..=9999).contains(&year) {
        return None;
    }
    let max_day = days_in_month(year, month)?;
    if day == 0 || day > max_day {
        return None;
    }

    let mut time_segs = hms.split(':');
    let hour = time_segs.next()?.parse::<u64>().ok()?;
    let min = time_segs.next()?.parse::<u64>().ok()?;
    let sec = time_segs.next()?.parse::<u64>().ok()?;
    if time_segs.next().is_some() || hour > 23 || min > 59 || sec > 60 {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let secs_in_day = (hour * 3600 + min * 60 + sec) as i64;
    days.checked_mul(86_400)?.checked_add(secs_in_day)
}

fn parse_month(mon: &str) -> Option<u32> {
    match mon {
        "Jan" => Some(1),
        "Feb" => Some(2),
        "Mar" => Some(3),
        "Apr" => Some(4),
        "May" => Some(5),
        "Jun" => Some(6),
        "Jul" => Some(7),
        "Aug" => Some(8),
        "Sep" => Some(9),
        "Oct" => Some(10),
        "Nov" => Some(11),
        "Dec" => Some(12),
        _ => None,
    }
}

fn days_in_month(year: i64, month: u32) -> Option<u32> {
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => Some(if leap { 29 } else { 28 }),
        _ => None,
    }
}

/// Howard Hinnant's civil-date to Unix days algorithm.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

async fn handle_sse_frame(
    frame: SseFrame,
    tx: &mpsc::Sender<Result<StreamEvent, ProviderError>>,
    sent_done: &mut bool,
    pending_done_reason: &mut Option<String>,
) -> bool {
    match frame {
        SseFrame::Done => {
            if !*sent_done {
                *sent_done = true;
                let reason = pending_done_reason
                    .take()
                    .unwrap_or_else(|| "stop".to_string());
                let _ = tx.send(Ok(StreamEvent::Done { reason })).await;
            }
            true
        }
        SseFrame::Data(raw) => match serde_json::from_str::<ChatChunk>(&raw) {
            Ok(chunk) => {
                if let Some(err_payload) = chunk.error {
                    let msg = err_payload
                        .message
                        .unwrap_or_else(|| "provider reported stream error".to_string());
                    let _ = tx.send(Ok(StreamEvent::Error(msg))).await;
                    return true;
                }
                if let Some(usage) = chunk.usage {
                    if tx
                        .send(Ok(StreamEvent::Usage(Usage {
                            prompt_tokens: usage.prompt_tokens,
                            completion_tokens: usage.completion_tokens,
                        })))
                        .await
                        .is_err()
                    {
                        return true;
                    }
                }
                for choice in chunk.choices {
                    if let Some(content) = choice.delta.content {
                        if !content.is_empty()
                            && tx.send(Ok(StreamEvent::TextDelta(content))).await.is_err()
                        {
                            return true;
                        }
                    }
                    if let Some(tc_list) = choice.delta.tool_calls {
                        let mut next_index = 0_usize;
                        for tc in tc_list {
                            let index = tc.index.unwrap_or(next_index);
                            next_index = next_index.max(index.saturating_add(1));
                            let delta = ToolCallDelta {
                                index,
                                id: tc.id,
                                name: tc.function.as_ref().and_then(|f| f.name.clone()),
                                arguments_delta: tc
                                    .function
                                    .and_then(|f| f.arguments)
                                    .unwrap_or_default(),
                            };
                            if tx
                                .send(Ok(StreamEvent::ToolCallDelta(delta)))
                                .await
                                .is_err()
                            {
                                return true;
                            }
                        }
                    }
                    if let Some(reason) = choice.finish_reason {
                        if pending_done_reason.is_none() {
                            *pending_done_reason = Some(reason);
                        }
                    }
                }
                false
            }
            Err(err) => {
                warn!(error = %err, "malformed SSE JSON chunk");
                let _ = tx
                    .send(Err(ProviderError::Parse {
                        message: format!("invalid SSE JSON chunk: {err}"),
                    }))
                    .await;
                true
            }
        },
    }
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct ChatCompletionBody<'a> {
    model: &'a str,
    messages: &'a [WireMessage],
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<&'a [WireTool]>,
    max_tokens: u32,
    temperature: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<serde_json::Value>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<&'a [String]>,
}

#[derive(Serialize)]
struct WireMessage {
    role: &'static str,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<WireToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

impl From<&Message> for WireMessage {
    fn from(m: &Message) -> Self {
        let role = match m.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        };
        let tool_calls = m.tool_calls.as_ref().map(|calls| {
            calls
                .iter()
                .map(|c| WireToolCall {
                    id: c.id.clone(),
                    call_type: "function",
                    function: WireFunctionCall {
                        name: c.name.clone(),
                        arguments: c.arguments_json.clone(),
                    },
                })
                .collect()
        });
        Self {
            role,
            content: m.content.clone(),
            tool_calls,
            tool_call_id: m.tool_call_id.clone(),
        }
    }
}

#[derive(Serialize)]
struct WireToolCall {
    id: String,
    #[serde(rename = "type")]
    call_type: &'static str,
    function: WireFunctionCall,
}

#[derive(Serialize)]
struct WireFunctionCall {
    name: String,
    arguments: String,
}

#[derive(Serialize)]
struct WireTool {
    #[serde(rename = "type")]
    tool_type: &'static str,
    function: WireToolFn,
}

#[derive(Serialize)]
struct WireToolFn {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

impl From<&ToolSpec> for WireTool {
    fn from(t: &ToolSpec) -> Self {
        Self {
            tool_type: "function",
            function: WireToolFn {
                name: t.name.clone(),
                description: t.description.clone(),
                parameters: t.parameters.clone(),
            },
        }
    }
}

#[derive(Deserialize)]
struct ChunkError {
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct ChatChunk {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    usage: Option<ChunkUsage>,
    #[serde(default)]
    error: Option<ChunkError>,
}

#[derive(Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    delta: ChunkDelta,
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct ChunkDelta {
    content: Option<String>,
    tool_calls: Option<Vec<ChunkToolCall>>,
}

#[derive(Deserialize)]
struct ChunkToolCall {
    index: Option<usize>,
    id: Option<String>,
    function: Option<ChunkFunction>,
}

#[derive(Deserialize)]
struct ChunkFunction {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct ChunkUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    async fn spawn_mock_server<F, Fut>(handler: F) -> String
    where
        F: Fn(tokio::net::TcpStream, usize) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let counter = Arc::new(AtomicUsize::new(0));
        let handler = Arc::new(handler);

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let idx = counter.fetch_add(1, Ordering::SeqCst);
                let h = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = [0_u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    h(stream, idx).await;
                });
            }
        });

        format!("http://{addr}/v1")
    }

    async fn spawn_recording_server(
        requests: Arc<Mutex<Vec<String>>>,
        responses: Vec<String>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let counter = Arc::new(AtomicUsize::new(0));
        let responses = Arc::new(responses);

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let idx = counter.fetch_add(1, Ordering::SeqCst);
                let reqs = Arc::clone(&requests);
                let resps = Arc::clone(&responses);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut chunk = [0_u8; 4096];
                    let mut expected_len: Option<usize> = None;
                    let mut header_end: Option<usize> = None;
                    loop {
                        let Ok(n) = timeout(Duration::from_secs(2), stream.read(&mut chunk)).await
                        else {
                            break;
                        };
                        let Ok(n) = n else { break };
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&chunk[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                let end = pos + 4;
                                header_end = Some(end);
                                let headers = String::from_utf8_lossy(&raw[..pos]);
                                for line in headers.lines() {
                                    if let Some(val) =
                                        line.to_ascii_lowercase().strip_prefix("content-length:")
                                    {
                                        expected_len = val.trim().parse::<usize>().ok();
                                    }
                                }
                            }
                        }
                        if let Some(end) = header_end {
                            if raw.len() >= end + expected_len.unwrap_or(0) {
                                break;
                            }
                        }
                    }
                    if let Ok(mut g) = reqs.lock() {
                        g.push(String::from_utf8_lossy(&raw).into_owned());
                    }
                    if let Some(resp) = resps.get(idx).or_else(|| resps.last()) {
                        let _ = stream.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });

        format!("http://{addr}/v1")
    }

    #[tokio::test]
    async fn retries_429_with_retry_after_then_streams_sse() {
        let base_url = spawn_mock_server(|mut stream, idx| async move {
            if idx == 0 {
                let resp = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 4\r\n\r\nslow";
                let _ = stream.write_all(resp.as_bytes()).await;
            } else {
                let body = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"lo!\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n",
                    "data: [DONE]\n\n"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        })
        .await;

        let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url,
            max_retries: 2,
            base_backoff: Duration::from_millis(10),
            ..Default::default()
        })
        .expect("provider");

        let mut stream = provider
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                ..Default::default()
            })
            .await
            .expect("complete");

        let mut text = String::new();
        let mut usage_before_done = false;
        let mut done = false;
        while let Some(ev) = stream.next().await {
            match ev.expect("event") {
                StreamEvent::TextDelta(t) => text.push_str(&t),
                StreamEvent::Usage(u) => {
                    assert_eq!(u.prompt_tokens, 10);
                    assert_eq!(u.completion_tokens, 2);
                    assert!(!done, "usage must arrive before Done");
                    usage_before_done = true;
                }
                StreamEvent::Done { reason } => {
                    assert_eq!(reason, "stop");
                    done = true;
                }
                _ => {}
            }
        }
        assert_eq!(text, "Hello!");
        assert!(usage_before_done);
        assert!(done);
    }

    #[tokio::test]
    async fn cancellation_aborts_mid_stream() {
        let base_url = spawn_mock_server(|mut stream, _| async move {
            let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
            let _ = stream.write_all(headers.as_bytes()).await;
            let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"part1\"}}]}\n\n";
            let framed = format!("{:x}\r\n{}\r\n", chunk.len(), chunk);
            let _ = stream.write_all(framed.as_bytes()).await;
            sleep(Duration::from_secs(10)).await;
        })
        .await;

        let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url,
            ..Default::default()
        })
        .expect("provider");

        let cancel = CancellationToken::new();
        let mut stream = provider
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                cancellation: cancel.clone(),
                ..Default::default()
            })
            .await
            .expect("complete");

        let first = stream.next().await.expect("first").expect("ok");
        assert_eq!(first, StreamEvent::TextDelta("part1".to_string()));
        cancel.cancel();

        let second = stream.next().await.expect("second");
        assert!(matches!(second, Err(ProviderError::Cancelled)));
    }

    #[tokio::test]
    async fn rejects_http_redirect_without_following() {
        let target_hits = Arc::new(AtomicUsize::new(0));
        let target_hits_clone = Arc::clone(&target_hits);
        let target_url = spawn_mock_server(move |mut stream, _| {
            let hits = Arc::clone(&target_hits_clone);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        })
        .await;

        let base_url = spawn_mock_server(move |mut stream, _| {
            let loc = format!("{target_url}/chat/completions");
            async move {
                let resp = format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: {loc}\r\nContent-Length: 0\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        })
        .await;

        let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url,
            api_key: Some("secret-token-123".to_string()),
            max_retries: 2,
            ..Default::default()
        })
        .expect("provider");

        let err = match provider
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                ..Default::default()
            })
            .await
        {
            Ok(_) => panic!("redirect must be rejected"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("redirect refused"));
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn enforces_https_for_non_loopback_api_key_and_validates_header() {
        let insecure = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url: "http://api.example.com/v1".to_string(),
            api_key: Some("sk-test".to_string()),
            ..Default::default()
        });
        assert!(matches!(insecure, Err(ProviderError::BadRequest { .. })));

        let secure = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url: "https://api.example.com/v1".to_string(),
            api_key: Some("sk-test".to_string()),
            ..Default::default()
        });
        assert!(secure.is_ok());

        let loopback_http = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            api_key: Some("local-key".to_string()),
            ..Default::default()
        });
        assert!(loopback_http.is_ok());

        let bad_header = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url: "https://api.example.com/v1".to_string(),
            api_key: Some("sk-bad\r\nInjected: 1".to_string()),
            ..Default::default()
        });
        assert!(matches!(bad_header, Err(ProviderError::BadRequest { .. })));

        let default_cfg = OpenAiCompatConfig::default();
        assert!(default_cfg.capabilities.is_local);
        assert!(default_cfg.include_usage_stream_option);
    }

    #[test]
    fn debug_redacts_api_key() {
        let cfg = OpenAiCompatConfig {
            base_url: "https://api.example.com/v1?api-version=2024-02-01&key=supersecret"
                .to_string(),
            api_key: Some("sk-super-secret-value-999999".to_string()),
            ..Default::default()
        };
        let cfg_dbg = format!("{cfg:?}");
        assert!(cfg_dbg.contains("Some(\"[REDACTED]\")"));
        assert!(!cfg_dbg.contains("sk-super-secret-value-999999"));
        assert!(!cfg_dbg.contains("supersecret"));

        let provider = OpenAiCompatProvider::new(cfg).expect("provider");
        let prov_dbg = format!("{provider:?}");
        assert!(prov_dbg.contains("Some(\"[REDACTED]\")"));
        assert!(!prov_dbg.contains("sk-super-secret-value-999999"));
        assert!(!prov_dbg.contains("supersecret"));
    }

    #[tokio::test]
    async fn truncated_eof_emits_network_error() {
        let base_url = spawn_mock_server(|mut stream, _| async move {
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        })
        .await;

        let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url,
            ..Default::default()
        })
        .expect("provider");

        let mut stream = provider
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                ..Default::default()
            })
            .await
            .expect("complete");

        let first = stream.next().await.expect("first").expect("ok");
        assert_eq!(first, StreamEvent::TextDelta("partial".to_string()));
        let second = stream.next().await.expect("second");
        assert!(matches!(second, Err(ProviderError::Network { .. })));
    }

    #[tokio::test]
    async fn caps_error_body_and_redacts_secrets() {
        let secret = "my-custom-secret-token-xyz";
        let base_url = spawn_mock_server(move |mut stream, _| async move {
            let prefix = format!("bad auth with Bearer {secret} and {secret} ");
            let mut body = prefix;
            body.push_str(&"E".repeat(MAX_ERROR_BODY_BYTES + 8192));
            let resp = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        })
        .await;

        let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url,
            api_key: Some(secret.to_string()),
            max_retries: 0,
            ..Default::default()
        })
        .expect("provider");

        let err = match provider
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                ..Default::default()
            })
            .await
        {
            Ok(_) => panic!("401 must fail"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(!msg.contains(secret));
        assert!(msg.contains("[REDACTED]"));
        assert!(msg.contains("truncated"));
        assert!(msg.len() <= MAX_ERROR_BODY_BYTES + 512);
    }

    #[tokio::test]
    async fn assigns_distinct_indices_when_tool_call_index_missing() {
        let base_url = spawn_mock_server(|mut stream, _| async move {
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[",
                "{\"id\":\"c1\",\"function\":{\"name\":\"read\",\"arguments\":\"{}\"}},",
                "{\"id\":\"c2\",\"function\":{\"name\":\"write\",\"arguments\":\"{}\"}}",
                "]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        })
        .await;

        let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url,
            ..Default::default()
        })
        .expect("provider");

        let mut stream = provider
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                ..Default::default()
            })
            .await
            .expect("complete");

        let mut indices = Vec::new();
        while let Some(ev) = stream.next().await {
            if let StreamEvent::ToolCallDelta(tc) = ev.expect("ok") {
                indices.push(tc.index);
            }
        }
        assert_eq!(indices, vec![0, 1]);
    }

    #[tokio::test]
    async fn preserves_query_params_and_retries_without_stream_options_on_400() {
        let reqs = Arc::new(Mutex::new(Vec::new()));
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let err_body = "unknown field: stream_options";
        let responses = vec![
            format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\n\r\n{}",
                err_body.len(),
                err_body
            ),
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                sse.len(),
                sse
            ),
        ];
        let base_no_query = spawn_recording_server(Arc::clone(&reqs), responses).await;
        let base_url = format!("{base_no_query}/?api-version=2024-02-01");

        let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url,
            ..Default::default()
        })
        .expect("provider");
        assert_eq!(
            provider.chat_url().as_str(),
            format!("{base_no_query}/chat/completions?api-version=2024-02-01")
        );
        assert_eq!(
            provider.models_url().as_str(),
            format!("{base_no_query}/models?api-version=2024-02-01")
        );

        let mut stream = provider
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                seed: Some(42),
                grammar: Some(Grammar::JsonSchema("{\"type\":\"object\"}".to_string())),
                ..Default::default()
            })
            .await
            .expect("complete");
        while let Some(ev) = stream.next().await {
            let _ = ev.expect("ok");
        }

        let captured = reqs.lock().expect("lock").clone();
        assert_eq!(captured.len(), 2);
        assert!(captured[0].starts_with("POST /v1/chat/completions?api-version=2024-02-01 "));
        assert!(captured[0].contains("\"stream_options\""));
        assert!(captured[0].contains("\"seed\":42"));
        assert!(captured[0].contains("\"response_format\""));
        assert!(!captured[1].contains("\"stream_options\""));
    }

    #[test]
    fn loopback_check_handles_schemes_trailing_dot_and_v4_mapped() {
        assert!(is_loopback_url("http://127.0.0.1:11434/v1"));
        assert!(is_loopback_url("https://127.0.0.1:11434/v1"));
        assert!(is_loopback_url("http://localhost:8080/v1"));
        assert!(is_loopback_url("http://localhost.:8080/v1"));
        assert!(is_loopback_url("http://[::1]:8080/v1"));
        assert!(is_loopback_url("http://[::ffff:127.0.0.1]:8080/v1"));

        assert!(!is_loopback_url("ftp://127.0.0.1:21/v1"));
        assert!(!is_loopback_url("file:///localhost/etc/passwd"));
        assert!(!is_loopback_url("ws://localhost:8080/v1"));
        assert!(!is_loopback_url("http://localhost..:8080/v1"));
        assert!(!is_loopback_url("http://127.0.0.10.evil.com/v1"));
        assert!(!is_loopback_url("http://localhost.evil.com/v1"));
        assert!(!is_loopback_url("http://[::ffff:10.0.0.1]:8080/v1"));
    }

    #[test]
    fn retry_after_supports_numeric_and_http_dates_and_backoff_caps() {
        let now = UNIX_EPOCH + Duration::from_secs(784_111_770); // 1994-11-06 08:49:30 GMT
        assert_eq!(parse_retry_after("12", now), Some(12));
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", now),
            Some(7)
        );
        assert_eq!(
            parse_retry_after("Sunday, 06-Nov-94 08:49:37 GMT", now),
            Some(7)
        );
        assert_eq!(parse_retry_after("Sun Nov  6 08:49:37 1994", now), Some(7));
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:00 GMT", now),
            Some(0)
        );
        assert_eq!(parse_retry_after("not-a-date", now), None);

        let d1 = compute_backoff_delay(Duration::from_millis(200), 1, None);
        assert!(d1 >= Duration::from_millis(200) && d1 < Duration::from_millis(250));
        let d2 = compute_backoff_delay(Duration::from_millis(200), 2, None);
        assert!(d2 >= Duration::from_millis(400) && d2 < Duration::from_millis(450));
        let d_cap = compute_backoff_delay(Duration::from_secs(10), 20, None);
        assert_eq!(d_cap, Duration::from_secs(MAX_BACKOFF_SECS));
        let d_ra = compute_backoff_delay(Duration::from_secs(1), 1, Some(999));
        assert_eq!(d_ra, Duration::from_secs(MAX_RETRY_AFTER_SECS));
    }

    #[test]
    fn rate_limit_and_auth_error_display_are_clean() {
        let rl_some = ProviderError::RateLimit {
            message: "slow down".to_string(),
            retry_after_secs: Some(5),
        }
        .to_string();
        assert!(rl_some.contains("retry-after: 5s"));
        assert!(!rl_some.contains("Some("));

        let rl_none = ProviderError::RateLimit {
            message: "slow down".to_string(),
            retry_after_secs: None,
        }
        .to_string();
        assert!(rl_none.contains("retry-after: unspecified"));
        assert!(!rl_none.contains("None"));

        let auth = ProviderError::Auth {
            message: "bad key".to_string(),
        }
        .to_string();
        assert!(auth.contains("API key environment variable"));
        assert!(!auth.contains("keychain"));
    }

    #[tokio::test]
    async fn does_not_retry_501_and_retries_503() {
        let hits_501 = Arc::new(AtomicUsize::new(0));
        let hits_501_c = Arc::clone(&hits_501);
        let url_501 = spawn_mock_server(move |mut stream, _| {
            let h = Arc::clone(&hits_501_c);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                let resp = "HTTP/1.1 501 Not Implemented\r\nContent-Length: 3\r\n\r\nnop";
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        })
        .await;
        let p501 = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url: url_501,
            max_retries: 2,
            base_backoff: Duration::from_millis(5),
            ..Default::default()
        })
        .expect("provider");
        let err = match p501
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                ..Default::default()
            })
            .await
        {
            Ok(_) => panic!("501 must fail"),
            Err(e) => e,
        };
        assert!(matches!(err, ProviderError::Server { .. }));
        assert_eq!(hits_501.load(Ordering::SeqCst), 1);

        let hits_503 = Arc::new(AtomicUsize::new(0));
        let hits_503_c = Arc::clone(&hits_503);
        let url_503 = spawn_mock_server(move |mut stream, idx| {
            let h = Arc::clone(&hits_503_c);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                if idx == 0 {
                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\nbusy";
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else {
                    let body = "data: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            }
        })
        .await;
        let p503 = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url: url_503,
            max_retries: 2,
            base_backoff: Duration::from_millis(5),
            ..Default::default()
        })
        .expect("provider");
        let mut s = p503
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                ..Default::default()
            })
            .await
            .expect("503 retry succeeds");
        assert!(matches!(s.next().await, Some(Ok(StreamEvent::Done { .. }))));
        assert_eq!(hits_503.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn dropping_stream_closes_connection_promptly() {
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
        let closed_tx = Arc::new(Mutex::new(Some(closed_tx)));
        let base_url = spawn_mock_server(move |mut stream, _| {
            let closed_tx = Arc::clone(&closed_tx);
            async move {
                let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
                let _ = stream.write_all(headers.as_bytes()).await;
                let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n";
                let framed = format!("{:x}\r\n{}\r\n", chunk.len(), chunk);
                let _ = stream.write_all(framed.as_bytes()).await;
                let mut buf = [0_u8; 16];
                let _ = timeout(Duration::from_secs(5), stream.read(&mut buf)).await;
                if let Ok(mut g) = closed_tx.lock() {
                    if let Some(tx) = g.take() {
                        let _ = tx.send(());
                    }
                }
            }
        })
        .await;

        let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url,
            idle_stream_timeout: Duration::from_secs(30),
            ..Default::default()
        })
        .expect("provider");

        let mut stream = provider
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                ..Default::default()
            })
            .await
            .expect("complete");
        let first = stream.next().await.expect("first").expect("ok");
        assert_eq!(first, StreamEvent::TextDelta("first".to_string()));
        drop(stream);

        timeout(Duration::from_secs(2), closed_rx)
            .await
            .expect("server must observe client disconnect promptly")
            .expect("oneshot");
    }

    #[tokio::test]
    async fn health_respects_request_timeout_cap() {
        let base_url = spawn_mock_server(|_stream, _| async move {
            sleep(Duration::from_secs(5)).await;
        })
        .await;

        let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
            base_url,
            request_timeout: Duration::from_millis(150),
            ..Default::default()
        })
        .expect("provider");

        let start = std::time::Instant::now();
        let status = provider.health().await;
        assert!(matches!(status, HealthStatus::Unreachable { .. }));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
