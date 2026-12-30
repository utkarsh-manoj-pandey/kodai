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
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::timeout;

/// Bounded stream channel capacity.
const LOCAL_STREAM_CAP: usize = 64;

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
    /// Construct a new [`LocalEngineProvider`].
    pub fn new(cfg: LocalEngineConfig) -> Result<Self, ProviderError> {
        let client = reqwest::Client::builder()
            .no_proxy()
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
struct LocalChatBody<'a> {
    model: &'a str,
    messages: Vec<LocalMsg<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<LocalTool<'a>>>,
    max_tokens: u32,
    temperature: f32,
    stream: bool,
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
    tokens: Vec<serde_json::Value>,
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
            let err_body = resp.text().await.unwrap_or_default();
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

                for frame in frames {
                    match frame {
                        SseFrame::Done => {
                            saw_done = true;
                            let _ = tx
                                .send(Ok(StreamEvent::Done {
                                    reason: "stop".to_string(),
                                }))
                                .await;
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
                                    return;
                                }
                            };
                            if let Some(err_payload) = parsed.error {
                                let msg = err_payload.message.unwrap_or_else(|| {
                                    "local engine reported stream error".to_string()
                                });
                                let _ = tx.send(Ok(StreamEvent::Error(msg))).await;
                                return;
                            }
                            if let Some(usage) = parsed.usage {
                                let _ = tx
                                    .send(Ok(StreamEvent::Usage(Usage {
                                        prompt_tokens: usage.prompt_tokens,
                                        completion_tokens: usage.completion_tokens,
                                    })))
                                    .await;
                            }
                            for choice in parsed.choices {
                                if let Some(text) = choice.delta.content {
                                    if !text.is_empty()
                                        && tx.send(Ok(StreamEvent::TextDelta(text))).await.is_err()
                                    {
                                        return;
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
                                            return;
                                        }
                                    }
                                }
                                if let Some(reason) = choice.finish_reason {
                                    saw_done = true;
                                    let _ = tx.send(Ok(StreamEvent::Done { reason })).await;
                                }
                            }
                        }
                    }
                }
            }

            if !saw_done {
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
        let req_fut = self
            .client
            .post(self.tokenize_url())
            .header(CONTENT_TYPE, "application/json")
            .header(AUTHORIZATION, format!("Bearer {}", self.cfg.api_key))
            .json(&serde_json::json!({ "content": text }))
            .send();
        let res = timeout(Duration::from_secs(5), req_fut).await;

        if let Ok(Ok(resp)) = res {
            if resp.status().is_success() {
                if let Ok(parsed) = resp.json::<TokenizeResponse>().await {
                    return Ok(TokenCount {
                        tokens: parsed.tokens.len(),
                        approximate: false,
                    });
                }
            }
        }
        Ok(estimate_tokens(text))
    }

    async fn health(&self) -> HealthStatus {
        let res = self
            .client
            .get(self.health_url())
            .header(AUTHORIZATION, format!("Bearer {}", self.cfg.api_key))
            .send()
            .await;
        match res {
            Ok(resp) if resp.status().is_success() => HealthStatus::Healthy {
                detail: format!("local engine ready at {}", self.cfg.base_url),
            },
            Ok(resp) => HealthStatus::Degraded {
                reason: format!("local engine returned HTTP {}", resp.status()),
            },
            Err(e) => HealthStatus::Unreachable {
                reason: e.to_string(),
            },
        }
    }
}
