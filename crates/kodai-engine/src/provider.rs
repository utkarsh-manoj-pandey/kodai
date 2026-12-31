//! Local inference provider (`LocalEngineProvider`) and K9 `KvSnapshot` seam.

use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use kodai_providers::sse::{SseFrame, SseParser, Utf8ChunkDecoder};
use kodai_providers::{
    estimate_tokens, CapabilityProfile, CompletionRequest, CompletionStream, Grammar, HealthStatus,
    LlmProvider, Message, ProviderError, Role, StreamEvent, TokenCount, ToolCallDelta, ToolSpec,
    Usage,
};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::manifest::validate_loopback_url;

/// Bounded stream channel capacity.
const LOCAL_STREAM_CAP: usize = 64;
/// Maximum HTTP error body read into memory (16 KiB).
const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;
/// Maximum `/tokenize` JSON response body read into memory (4 MiB).
const MAX_TOKENIZE_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Snapshot compatibility key for K9 KV-cache snapshots (full persistence in M05).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SnapshotKey {
    /// Model SHA-256 hex digest.
    pub model_sha256: String,
    /// Quantization tag.
    pub quant: String,
    /// Context window size.
    pub ctx_size: u32,
    /// KV cache type (`f16`, `q8_0`, `q4_0`).
    pub kv_type: String,
    /// Engine version tag.
    pub engine_version: String,
    /// Stable prefix hash.
    pub prefix_hash: String,
}

/// Trait seam for saving/restoring engine prompt KV snapshots (implemented in M05).
#[async_trait]
pub trait KvSnapshot: Send + Sync {
    /// Save the current slot's KV prefix snapshot under `key`.
    async fn save(&self, key: &SnapshotKey) -> Result<(), String>;
    /// Restore a previously saved KV snapshot (`Ok(false)` when unsupported or cache miss).
    async fn restore(&self, key: &SnapshotKey) -> Result<bool, String>;
}

/// Default no-op [`KvSnapshot`] implementation for M03.
#[derive(Debug, Default)]
pub struct NoopKvSnapshot;

#[async_trait]
impl KvSnapshot for NoopKvSnapshot {
    async fn save(&self, _key: &SnapshotKey) -> Result<(), String> {
        Ok(())
    }

    async fn restore(&self, _key: &SnapshotKey) -> Result<bool, String> {
        Ok(false)
    }
}

/// Configuration for [`LocalEngineProvider`].
#[derive(Debug, Clone)]
pub struct LocalEngineConfig {
    /// Provider identifier (`"local"`).
    pub id: String,
    /// Sidecar root URL (`http://127.0.0.1:<port>`).
    pub base_url: String,
    /// Per-launch Bearer API key.
    pub api_key: String,
    /// Model identifier / display name.
    pub model: String,
    /// Capability profile.
    pub capabilities: CapabilityProfile,
    /// Connect/headers timeout.
    pub request_timeout: Duration,
    /// Idle timeout between streaming chunks.
    pub idle_stream_timeout: Duration,
}

impl LocalEngineConfig {
    /// Build config pointing at a supervised loopback sidecar.
    #[must_use]
    pub fn new(base_url: String, api_key: String, model: String, ctx_size: usize) -> Self {
        Self {
            id: "local".to_string(),
            base_url,
            api_key,
            model: model.clone(),
            capabilities: CapabilityProfile {
                context_window: ctx_size,
                supports_native_tools: false,
                supports_grammar: true,
                is_local: true,
                model,
            },
            request_timeout: Duration::from_secs(30),
            idle_stream_timeout: Duration::from_secs(120),
        }
    }
}

/// [`LlmProvider`] backed by a Kodai-managed `llama-server` loopback sidecar.
#[derive(Debug, Clone)]
pub struct LocalEngineProvider {
    cfg: LocalEngineConfig,
    client: reqwest::Client,
}

impl LocalEngineProvider {
    /// Construct a new [`LocalEngineProvider`] bound to a loopback sidecar only.
    pub fn new(cfg: LocalEngineConfig) -> Result<Self, ProviderError> {
        validate_loopback_url(&cfg.base_url)
            .map_err(|message| ProviderError::BadRequest { message })?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(cfg.request_timeout)
            .build()
            .map_err(|e| ProviderError::Network {
                message: format!("failed to build local engine HTTP client: {e}"),
            })?;
        Ok(Self { cfg, client })
    }

    fn chat_url(&self) -> String {
        format!(
            "{}/v1/chat/completions",
            self.cfg.base_url.trim_end_matches('/')
        )
    }

    fn health_url(&self) -> String {
        format!("{}/health", self.cfg.base_url.trim_end_matches('/'))
    }

    fn tokenize_url(&self) -> String {
        format!("{}/tokenize", self.cfg.base_url.trim_end_matches('/'))
    }
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct LocalChatBody<'a> {
    model: &'a str,
    messages: Vec<LocalMsg<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<LocalTool<'a>>>,
    max_tokens: u32,
    temperature: f32,
    stream: bool,
    stream_options: StreamOptions,
    cache_prompt: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stop: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grammar: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id_slot: Option<i32>,
}

#[derive(Serialize)]
struct LocalMsg<'a> {
    role: &'static str,
    content: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<LocalOutToolCall<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
}

#[derive(Serialize)]
struct LocalOutToolCall<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    call_type: &'static str,
    function: LocalOutFunction<'a>,
}

#[derive(Serialize)]
struct LocalOutFunction<'a> {
    name: &'a str,
    arguments: &'a str,
}

#[derive(Serialize)]
struct LocalTool<'a> {
    #[serde(rename = "type")]
    tool_type: &'static str,
    function: LocalToolFn<'a>,
}

#[derive(Serialize)]
struct LocalToolFn<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a serde_json::Value,
}

#[derive(Deserialize)]
struct ChunkError {
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct ChunkPayload {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    #[serde(default)]
    usage: Option<ChunkUsage>,
    #[serde(default)]
    error: Option<ChunkError>,
}

#[derive(Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    delta: ChunkDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct ChunkDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ChunkToolCall>>,
}

#[derive(Deserialize)]
struct ChunkToolCall {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<ChunkToolFn>,
}

#[derive(Deserialize)]
struct ChunkToolFn {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct ChunkUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

#[derive(Deserialize)]
struct TokenizeResponse {
    tokens: Vec<serde::de::IgnoredAny>,
}

async fn read_body_capped(resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(max_bytes.min(4096));
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| e.to_string())?;
        let remaining = max_bytes.saturating_sub(out.len());
        if remaining == 0 {
            break;
        }
        let take = remaining.min(chunk.len());
        out.extend_from_slice(&chunk[..take]);
        if out.len() >= max_bytes {
            break;
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn emit_sse_frames(
    frames: Vec<SseFrame>,
    tx: &mpsc::Sender<Result<StreamEvent, ProviderError>>,
    saw_done: &mut bool,
    finish_reason: &mut Option<String>,
) -> bool {
    for frame in frames {
        match frame {
            SseFrame::Done => {
                if !*saw_done {
                    *saw_done = true;
                    let reason = finish_reason.take().unwrap_or_else(|| "stop".to_string());
                    let _ = tx.send(Ok(StreamEvent::Done { reason })).await;
                }
                return false;
            }
            SseFrame::Data(json_str) => {
                let parsed: ChunkPayload = match serde_json::from_str(&json_str) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = tx
                            .send(Err(ProviderError::Parse {
                                message: format!("invalid local engine chunk: {e}"),
                            }))
                            .await;
                        return false;
                    }
                };
                if let Some(err_payload) = parsed.error {
                    let msg = err_payload
                        .message
                        .unwrap_or_else(|| "local engine reported stream error".to_string());
                    let _ = tx.send(Ok(StreamEvent::Error(msg))).await;
                    return false;
                }
                if let Some(usage) = parsed.usage {
                    if tx
                        .send(Ok(StreamEvent::Usage(Usage {
                            prompt_tokens: usage.prompt_tokens,
                            completion_tokens: usage.completion_tokens,
                        })))
                        .await
                        .is_err()
                    {
                        return false;
                    }
                }
                for choice in parsed.choices {
                    if let Some(text) = choice.delta.content {
                        if !text.is_empty()
                            && tx.send(Ok(StreamEvent::TextDelta(text))).await.is_err()
                        {
                            return false;
                        }
                    }
                    if let Some(tcs) = choice.delta.tool_calls {
                        for tc in tcs {
                            let delta = ToolCallDelta {
                                index: tc.index,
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
                                return false;
                            }
                        }
                    }
                    if let Some(reason) = choice.finish_reason {
                        *finish_reason = Some(reason);
                    }
                }
            }
        }
    }
    true
}

fn to_local_msg(m: &Message) -> LocalMsg<'_> {
    let role = match m.role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    };
    let tool_calls = m.tool_calls.as_ref().map(|tcs| {
        tcs.iter()
            .map(|tc| LocalOutToolCall {
                id: &tc.id,
                call_type: "function",
                function: LocalOutFunction {
                    name: &tc.name,
                    arguments: &tc.arguments_json,
                },
            })
            .collect()
    });
    LocalMsg {
        role,
        content: &m.content,
        tool_calls,
        tool_call_id: m.tool_call_id.as_deref(),
    }
}

fn to_local_tool(t: &ToolSpec) -> LocalTool<'_> {
    LocalTool {
        tool_type: "function",
        function: LocalToolFn {
            name: &t.name,
            description: &t.description,
            parameters: &t.parameters,
        },
    }
}

#[async_trait]
impl LlmProvider for LocalEngineProvider {
    fn id(&self) -> &str {
        &self.cfg.id
    }

    fn capabilities(&self) -> &CapabilityProfile {
        &self.cfg.capabilities
    }

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionStream, ProviderError> {
        if req.cancellation.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }

        let (grammar, response_format) = match &req.grammar {
            Some(Grammar::Gbnf(g)) => (Some(g.as_str()), None),
            Some(Grammar::JsonSchema(schema_str)) => {
                let schema_val: serde_json::Value =
                    serde_json::from_str(schema_str).map_err(|e| ProviderError::BadRequest {
                        message: format!("invalid JSON schema grammar: {e}"),
                    })?;
                (
                    None,
                    Some(serde_json::json!({
                        "type": "json_schema",
                        "json_schema": {
                            "name": "kodai_tool_call",
                            "strict": true,
                            "schema": schema_val,
                        }
                    })),
                )
            }
            None => (None, None),
        };

        let body = LocalChatBody {
            model: &self.cfg.model,
            messages: req.messages.iter().map(to_local_msg).collect(),
            tools: req
                .tools
                .as_ref()
                .map(|ts| ts.iter().map(to_local_tool).collect()),
            max_tokens: req.max_tokens,
            temperature: req.temperature,
            stream: true,
            stream_options: StreamOptions {
                include_usage: true,
            },
            cache_prompt: true,
            seed: req.seed,
            stop: req.stop.clone(),
            grammar,
            response_format,
            id_slot: req.cache_key.as_ref().map(|_| 0),
        };

        let http_req = self
            .client
            .post(self.chat_url())
            .header(CONTENT_TYPE, "application/json")
            .header(AUTHORIZATION, format!("Bearer {}", self.cfg.api_key))
            .json(&body);

        let resp = tokio::select! {
            _ = req.cancellation.cancelled() => return Err(ProviderError::Cancelled),
            res = timeout(self.cfg.request_timeout, http_req.send()) => {
                res.map_err(|_| ProviderError::Network {
                    message: "timed out connecting to local inference sidecar".to_string(),
                })?.map_err(|e| ProviderError::Network {
                    message: e.to_string(),
                })?
            }
        };

        let status = resp.status();
        if !status.is_success() {
            let err_bytes = match timeout(
                Duration::from_secs(5),
                read_body_capped(resp, MAX_ERROR_BODY_BYTES),
            )
            .await
            {
                Ok(Ok(b)) => b,
                _ => Vec::new(),
            };
            let err_body = String::from_utf8_lossy(&err_bytes).into_owned();
            return Err(match status.as_u16() {
                401 | 403 => ProviderError::Auth { message: err_body },
                400..=499 => ProviderError::BadRequest {
                    message: format!("HTTP {status}: {err_body}"),
                },
                _ => ProviderError::Server {
                    message: format!("HTTP {status}: {err_body}"),
                },
            });
        }

        let (tx, rx) = mpsc::channel(LOCAL_STREAM_CAP);
        let cancel = req.cancellation.clone();
        let idle_timeout = self.cfg.idle_stream_timeout;

        tokio::spawn(async move {
            let mut byte_stream = resp.bytes_stream();
            let mut parser = SseParser::new();
            let mut utf8 = Utf8ChunkDecoder::new();
            let mut saw_done = false;
            let mut finish_reason: Option<String> = None;

            loop {
                let next_chunk = tokio::select! {
                    _ = cancel.cancelled() => {
                        let _ = tx.send(Err(ProviderError::Cancelled)).await;
                        return;
                    }
                    chunk = timeout(idle_timeout, byte_stream.next()) => chunk,
                };

                let chunk_opt = match next_chunk {
                    Ok(opt) => opt,
                    Err(_) => {
                        let _ = tx
                            .send(Err(ProviderError::Network {
                                message: "local engine SSE stream timed out".to_string(),
                            }))
                            .await;
                        return;
                    }
                };

                let Some(chunk_res) = chunk_opt else {
                    break;
                };
                let bytes = match chunk_res {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = tx
                            .send(Err(ProviderError::Network {
                                message: e.to_string(),
                            }))
                            .await;
                        return;
                    }
                };

                let chunk_str = utf8.push(&bytes);
                if chunk_str.is_empty() {
                    continue;
                }
                let frames = match parser.push_chunk(&chunk_str) {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = tx
                            .send(Err(ProviderError::Parse {
                                message: e.to_string(),
                            }))
                            .await;
                        return;
                    }
                };

                if !emit_sse_frames(frames, &tx, &mut saw_done, &mut finish_reason).await {
                    return;
                }
            }

            // Flush any trailing partial UTF-8 bytes and unfinished SSE event at EOF.
            let tail_utf8 = utf8.finish();
            if !tail_utf8.is_empty() {
                let frames = match parser.push_chunk(&tail_utf8) {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = tx
                            .send(Err(ProviderError::Parse {
                                message: e.to_string(),
                            }))
                            .await;
                        return;
                    }
                };
                if !emit_sse_frames(frames, &tx, &mut saw_done, &mut finish_reason).await {
                    return;
                }
            }
            let tail_frames = parser.finish();
            if !tail_frames.is_empty()
                && !emit_sse_frames(tail_frames, &tx, &mut saw_done, &mut finish_reason).await
            {
                return;
            }

            if !saw_done {
                let reason = finish_reason.unwrap_or_else(|| "stop".to_string());
                let _ = tx.send(Ok(StreamEvent::Done { reason })).await;
            }
        });

        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }

    async fn count_tokens(&self, text: &str) -> Result<TokenCount, ProviderError> {
        let limit = self.cfg.request_timeout.min(Duration::from_secs(5));
        let req_fut = self
            .client
            .post(self.tokenize_url())
            .header(CONTENT_TYPE, "application/json")
            .header(AUTHORIZATION, format!("Bearer {}", self.cfg.api_key))
            .json(&serde_json::json!({ "content": text }))
            .send();

        if let Ok(Ok(resp)) = timeout(limit, req_fut).await {
            if resp.status().is_success() {
                if let Ok(Ok(body)) =
                    timeout(limit, read_body_capped(resp, MAX_TOKENIZE_BODY_BYTES)).await
                {
                    if let Ok(parsed) = serde_json::from_slice::<TokenizeResponse>(&body) {
                        return Ok(TokenCount {
                            tokens: parsed.tokens.len(),
                            approximate: false,
                        });
                    }
                }
            }
        }
        Ok(estimate_tokens(text))
    }

    async fn health(&self) -> HealthStatus {
        let limit = self.cfg.request_timeout.min(Duration::from_secs(5));
        let res = timeout(
            limit,
            self.client
                .get(self.health_url())
                .header(AUTHORIZATION, format!("Bearer {}", self.cfg.api_key))
                .send(),
        )
        .await;
        match res {
            Ok(Ok(resp)) if resp.status().is_success() => HealthStatus::Healthy {
                detail: format!("local engine ready at {}", self.cfg.base_url),
            },
            Ok(Ok(resp)) => HealthStatus::Degraded {
                reason: format!("local engine returned HTTP {}", resp.status()),
            },
            Ok(Err(e)) => HealthStatus::Unreachable {
                reason: e.to_string(),
            },
            Err(_) => HealthStatus::Unreachable {
                reason: format!("health check timed out after {}s", limit.as_secs()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    async fn spawn_one_shot(raw_response: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req = vec![0_u8; 8192];
                let _ = sock.read(&mut req).await;
                let _ = sock.write_all(&raw_response).await;
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn rejects_non_loopback_url() {
        let cfg = LocalEngineConfig::new(
            "http://example.com:8080".into(),
            "secret".into(),
            "m".into(),
            4096,
        );
        assert!(LocalEngineProvider::new(cfg).is_err());

        let cfg2 = LocalEngineConfig::new(
            "http://localhost.evil.com:8080".into(),
            "secret".into(),
            "m".into(),
            4096,
        );
        assert!(LocalEngineProvider::new(cfg2).is_err());
    }

    #[tokio::test]
    async fn deduplicates_done_flushes_eof_and_emits_tool_call_deltas() {
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"tc1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"p\\\":\\\"a\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n"
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
            sse.len()
        );
        let base = spawn_one_shot(resp.into_bytes()).await;
        let provider =
            LocalEngineProvider::new(LocalEngineConfig::new(base, "k".into(), "m".into(), 4096))
                .expect("provider");
        let mut stream = provider
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "go")],
                ..CompletionRequest::default()
            })
            .await
            .expect("stream");

        let mut events = Vec::new();
        while let Some(ev) = stream.next().await {
            events.push(ev.expect("event"));
        }
        let done_count = events
            .iter()
            .filter(|e| matches!(e, StreamEvent::Done { .. }))
            .count();
        assert_eq!(done_count, 1);
        assert!(events.iter().any(
            |e| matches!(e, StreamEvent::ToolCallDelta(d) if d.name.as_deref() == Some("read"))
        ));
        let usage_idx = events
            .iter()
            .position(|e| matches!(e, StreamEvent::Usage(_)))
            .expect("usage event");
        let done_idx = events
            .iter()
            .position(|e| matches!(e, StreamEvent::Done { reason } if reason == "tool_calls"))
            .expect("done event");
        assert!(usage_idx < done_idx);

        // EOF flush without trailing newline delimiter
        let eof_sse = "data: {\"choices\":[{\"delta\":{\"content\":\"tail\"}}]}";
        let resp2 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{eof_sse}",
            eof_sse.len()
        );
        let base2 = spawn_one_shot(resp2.into_bytes()).await;
        let provider2 =
            LocalEngineProvider::new(LocalEngineConfig::new(base2, "k".into(), "m".into(), 4096))
                .expect("provider2");
        let mut s2 = provider2
            .complete(CompletionRequest::default())
            .await
            .expect("stream2");
        let mut saw_tail = false;
        while let Some(ev) = s2.next().await {
            if matches!(ev.expect("ev"), StreamEvent::TextDelta(t) if t == "tail") {
                saw_tail = true;
            }
        }
        assert!(saw_tail);
    }

    #[tokio::test]
    async fn caps_error_body_and_honors_cancellation() {
        let huge = "x".repeat(64 * 1024);
        let resp = format!(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{huge}",
            huge.len()
        );
        let base = spawn_one_shot(resp.into_bytes()).await;
        let provider =
            LocalEngineProvider::new(LocalEngineConfig::new(base, "k".into(), "m".into(), 4096))
                .expect("provider");
        let err = match provider.complete(CompletionRequest::default()).await {
            Ok(_) => panic!("expected server error"),
            Err(e) => e,
        };
        assert!(err.to_string().len() < MAX_ERROR_BODY_BYTES + 256);

        let token = CancellationToken::new();
        token.cancel();
        let res = provider
            .complete(CompletionRequest {
                cancellation: token,
                ..CompletionRequest::default()
            })
            .await;
        assert!(matches!(res, Err(ProviderError::Cancelled)));
    }
}
