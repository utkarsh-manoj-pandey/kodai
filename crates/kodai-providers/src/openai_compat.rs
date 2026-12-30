//! OpenAI-compatible HTTP + SSE streaming provider.
//!
//! Works with Ollama, LM Studio, llama.cpp server, vLLM, OpenRouter, OpenAI, etc.

use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use tracing::warn;

use crate::sse::{SseFrame, SseParser, Utf8ChunkDecoder};
use crate::types::{
    CapabilityProfile, CompletionRequest, HealthStatus, Message, ProviderError, Role, StreamEvent,
    TokenCount, ToolCallDelta, ToolSpec, Usage,
};
use crate::{estimate_tokens, CompletionStream, LlmProvider};

/// Maximum wait honored from a server-supplied `Retry-After` header (seconds).
const MAX_RETRY_AFTER_SECS: u64 = 60;

/// Bounded channel capacity for streaming events.
const STREAM_CHANNEL_CAPACITY: usize = 64;

/// Configuration for [`OpenAiCompatProvider`].
#[derive(Debug, Clone)]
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
}

impl Default for OpenAiCompatConfig {
    fn default() -> Self {
        Self {
            id: "openai-compat".to_string(),
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            api_key: None,
            model: "qwen2.5-coder:7b".to_string(),
            capabilities: CapabilityProfile::default(),
            request_timeout: Duration::from_secs(30),
            idle_stream_timeout: Duration::from_secs(60),
            max_retries: 3,
            base_backoff: Duration::from_millis(250),
        }
    }
}

/// OpenAI Chat Completions (`/chat/completions`) streaming provider.
#[derive(Debug, Clone)]
pub struct OpenAiCompatProvider {
    cfg: OpenAiCompatConfig,
    client: reqwest::Client,
}

impl OpenAiCompatProvider {
    /// Construct a new [`OpenAiCompatProvider`].
    pub fn new(cfg: OpenAiCompatConfig) -> Result<Self, ProviderError> {
        let mut builder = reqwest::Client::builder().connect_timeout(cfg.request_timeout);
        if is_loopback_url(&cfg.base_url) {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|e| ProviderError::Network {
            message: format!("failed to build HTTP client: {e}"),
        })?;
        Ok(Self { cfg, client })
    }

    fn chat_url(&self) -> String {
        format!(
            "{}/chat/completions",
            self.cfg.base_url.trim_end_matches('/')
        )
    }

    fn models_url(&self) -> String {
        format!("{}/models", self.cfg.base_url.trim_end_matches('/'))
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
                .post(self.chat_url())
                .header(CONTENT_TYPE, "application/json")
                .json(body);

            if let Some(key) = &self.cfg.api_key {
                http_req = http_req.header(AUTHORIZATION, format!("Bearer {key}"));
            }

            let send_fut = timeout(self.cfg.request_timeout, http_req.send());
            let resp_res = tokio::select! {
                _ = req.cancellation.cancelled() => return Err(ProviderError::Cancelled),
                res = send_fut => res,
            };

            let resp = match resp_res {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => {
                    if attempt < self.cfg.max_retries {
                        attempt += 1;
                        self.backoff_sleep(attempt, None, &req.cancellation).await?;
                        continue;
                    }
                    return Err(ProviderError::Network {
                        message: e.to_string(),
                    });
                }
                Err(_) => {
                    if attempt < self.cfg.max_retries {
                        attempt += 1;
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

            let retry_after = resp
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
            let err_body = resp.text().await.unwrap_or_default();

            if status.as_u16() == 401 || status.as_u16() == 403 {
                return Err(ProviderError::Auth { message: err_body });
            }
            if status.as_u16() == 429 {
                if attempt < self.cfg.max_retries {
                    attempt += 1;
                    self.backoff_sleep(attempt, retry_after, &req.cancellation)
                        .await?;
                    continue;
                }
                return Err(ProviderError::RateLimit {
                    message: err_body,
                    retry_after_secs: retry_after,
                });
            }
            if status.is_server_error() {
                if attempt < self.cfg.max_retries {
                    attempt += 1;
                    self.backoff_sleep(attempt, retry_after, &req.cancellation)
                        .await?;
                    continue;
                }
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
        let base_ms = self.cfg.base_backoff.as_millis() as u64;
        let exp_ms = base_ms.saturating_mul(1_u64 << attempt.min(6));
        // Deterministic sub-50ms jitter derived from attempt count
        let jitter_ms = u64::from(attempt.wrapping_mul(17) % 50);
        let delay = match retry_after_secs {
            Some(secs) => Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)),
            None => Duration::from_millis(exp_ms + jitter_ms),
        };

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

        let body = ChatCompletionBody {
            model: &self.cfg.model,
            messages: &wire_messages,
            tools: wire_tools.as_deref(),
            max_tokens: req.max_tokens,
            temperature: req.temperature,
            stream: true,
            stream_options: Some(StreamOptions {
                include_usage: true,
            }),
            stop: if req.stop.is_empty() {
                None
            } else {
                Some(&req.stop)
            },
        };

        let resp = self.send_with_retries(&body, &req).await?;
        let idle_timeout = self.cfg.idle_stream_timeout;
        let cancel = req.cancellation.clone();

        let (tx, rx) = mpsc::channel::<Result<StreamEvent, ProviderError>>(STREAM_CHANNEL_CAPACITY);

        tokio::spawn(async move {
            let mut byte_stream = resp.bytes_stream();
            let mut parser = SseParser::new();
            let mut utf8 = Utf8ChunkDecoder::new();
            let mut sent_done = false;

            loop {
                let next_chunk = tokio::select! {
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
                                message: e.to_string(),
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
                    if handle_sse_frame(frame, &tx, &mut sent_done).await {
                        return;
                    }
                }
            }

            let tail_text = utf8.finish();
            if !tail_text.is_empty() {
                if let Ok(frames) = parser.push_chunk(&tail_text) {
                    for frame in frames {
                        if handle_sse_frame(frame, &tx, &mut sent_done).await {
                            return;
                        }
                    }
                }
            }
            for frame in parser.finish() {
                if handle_sse_frame(frame, &tx, &mut sent_done).await {
                    return;
                }
            }

            if !sent_done {
                let _ = tx
                    .send(Ok(StreamEvent::Done {
                        reason: "stop".to_string(),
                    }))
                    .await;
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
        let mut req = self.client.get(self.models_url());
        if let Some(key) = &self.cfg.api_key {
            req = req.header(AUTHORIZATION, format!("Bearer {key}"));
        }
        match timeout(Duration::from_secs(5), req.send()).await {
            Ok(Ok(resp)) if resp.status().is_success() => HealthStatus::Healthy {
                detail: format!("{} ({})", self.cfg.base_url, self.cfg.model),
            },
            Ok(Ok(resp)) => HealthStatus::Degraded {
                reason: format!("HTTP {} from {}", resp.status(), self.models_url()),
            },
            Ok(Err(e)) => HealthStatus::Unreachable {
                reason: format!("could not reach {}: {e}", self.cfg.base_url),
            },
            Err(_) => HealthStatus::Unreachable {
                reason: format!("timeout reaching {}", self.cfg.base_url),
            },
        }
    }
}

fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if host_unbracketed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host_unbracketed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

async fn handle_sse_frame(
    frame: SseFrame,
    tx: &mpsc::Sender<Result<StreamEvent, ProviderError>>,
    sent_done: &mut bool,
) -> bool {
    match frame {
        SseFrame::Done => {
            if !*sent_done {
                *sent_done = true;
                let _ = tx
                    .send(Ok(StreamEvent::Done {
                        reason: "stop".to_string(),
                    }))
                    .await;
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
                    let _ = tx
                        .send(Ok(StreamEvent::Usage(Usage {
                            prompt_tokens: usage.prompt_tokens,
                            completion_tokens: usage.completion_tokens,
                        })))
                        .await;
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
                        for tc in tc_list {
                            let delta = ToolCallDelta {
                                index: tc.index.unwrap_or(0),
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
                        if !*sent_done {
                            *sent_done = true;
                            let _ = tx.send(Ok(StreamEvent::Done { reason })).await;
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
    use std::sync::Arc;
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
        let mut done = false;
        while let Some(ev) = stream.next().await {
            match ev.expect("event") {
                StreamEvent::TextDelta(t) => text.push_str(&t),
                StreamEvent::Done { .. } => done = true,
                _ => {}
            }
        }
        assert_eq!(text, "Hello!");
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

    #[test]
    fn loopback_check_rejects_spoofed_hostnames() {
        assert!(is_loopback_url("http://127.0.0.1:11434/v1"));
        assert!(is_loopback_url("http://localhost:8080/v1"));
        assert!(is_loopback_url("http://[::1]:8080/v1"));
        assert!(!is_loopback_url("http://127.0.0.10.evil.com/v1"));
        assert!(!is_loopback_url("http://localhost.evil.com/v1"));
    }
}
