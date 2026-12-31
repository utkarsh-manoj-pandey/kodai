//! Core types for LLM requests, streaming events, capabilities, and errors.

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

/// Conversation message role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// System prompt.
    System,
    /// User prompt or feedback.
    User,
    /// Assistant response (may include tool calls).
    Assistant,
    /// Tool execution observation.
    Tool,
}

/// A tool invocation requested by the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Provider-assigned tool call identifier.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Raw JSON arguments string.
    pub arguments_json: String,
}

/// A single message in the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// Message role.
    pub role: Role,
    /// Text content (may be empty when tool_calls are present).
    pub content: String,
    /// Tool calls emitted by the assistant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    /// Associated tool call ID when `role == Role::Tool`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    /// Construct a plain text message.
    #[must_use]
    pub fn text(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    /// Construct a tool result message.
    #[must_use]
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

/// JSON-schema specification of a tool exposed to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Tool name.
    pub name: String,
    /// Concise one-line description.
    pub description: String,
    /// JSON Schema for parameters.
    pub parameters: serde_json::Value,
}

/// Optional constrained decoding grammar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Grammar {
    /// GBNF grammar string (llama.cpp).
    Gbnf(String),
    /// JSON Schema constraint.
    JsonSchema(String),
}

/// Request parameters for [`crate::LlmProvider::complete`].
#[derive(Debug, Clone)]
pub struct CompletionRequest {
    /// Conversation history.
    pub messages: Vec<Message>,
    /// Available tools.
    pub tools: Option<Vec<ToolSpec>>,
    /// Optional grammar constraint.
    pub grammar: Option<Grammar>,
    /// Maximum tokens to generate.
    pub max_tokens: u32,
    /// Sampling temperature.
    pub temperature: f32,
    /// Optional deterministic seed.
    pub seed: Option<u64>,
    /// Stop sequences.
    pub stop: Vec<String>,
    /// Optional KV prefix cache key.
    pub cache_key: Option<String>,
    /// Cancellation token for aborting in-flight requests/streams.
    pub cancellation: CancellationToken,
}

impl Default for CompletionRequest {
    fn default() -> Self {
        Self {
            messages: Vec::new(),
            tools: None,
            grammar: None,
            max_tokens: 1024,
            temperature: 0.2,
            seed: None,
            stop: Vec::new(),
            cache_key: None,
            cancellation: CancellationToken::new(),
        }
    }
}

/// Incremental tool call delta from a streaming response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallDelta {
    /// Index of the tool call in the response.
    pub index: usize,
    /// Tool call ID (usually sent on the first delta).
    pub id: Option<String>,
    /// Tool name (usually sent on the first delta).
    pub name: Option<String>,
    /// Appended JSON arguments fragment.
    pub arguments_delta: String,
}

/// Token usage report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Usage {
    /// Input/prompt tokens.
    pub prompt_tokens: u64,
    /// Output/completion tokens.
    pub completion_tokens: u64,
}

/// Normalized streaming event emitted by [`crate::LlmProvider::complete`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Incremental assistant text.
    TextDelta(String),
    /// Incremental tool call fragment.
    ToolCallDelta(ToolCallDelta),
    /// Token usage update.
    Usage(Usage),
    /// Stream finished cleanly with normalized finish reason.
    Done {
        /// Normalized finish reason (`stop`, `tool_calls`, `length`, etc.).
        reason: String,
    },
    /// Stream-level error reported by the provider.
    Error(String),
}

/// Token count result with approximation flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenCount {
    /// Number of tokens.
    pub tokens: usize,
    /// `true` if estimated via heuristic rather than an exact tokenizer.
    pub approximate: bool,
}

/// Provider capability profile (static in M01; refined by Model Exam in M10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityProfile {
    /// Effective context window in tokens.
    pub context_window: usize,
    /// Whether native OpenAI/Anthropic-style tool calling is supported.
    pub supports_native_tools: bool,
    /// Whether GBNF/JSON-schema grammar constraints are supported.
    pub supports_grammar: bool,
    /// Whether this provider runs locally (no external egress).
    pub is_local: bool,
    /// Model identifier.
    pub model: String,
}

impl Default for CapabilityProfile {
    fn default() -> Self {
        Self {
            context_window: 16_384,
            supports_native_tools: true,
            supports_grammar: false,
            is_local: false,
            model: "default".to_string(),
        }
    }
}

/// Health check result for a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HealthStatus {
    /// Provider is reachable and ready.
    Healthy {
        /// Optional endpoint/model summary.
        detail: String,
    },
    /// Provider is reachable with degraded capabilities.
    Degraded {
        /// Reason for degradation.
        reason: String,
    },
    /// Provider is unreachable or misconfigured.
    Unreachable {
        /// Cause and suggested remediation.
        reason: String,
    },
}

fn format_retry_after(retry_after_secs: &Option<u64>) -> String {
    match retry_after_secs {
        Some(secs) => format!("retry-after: {secs}s"),
        None => "retry-after: unspecified".to_string(),
    }
}

/// Actionable provider errors.
#[derive(Debug, Error)]
pub enum ProviderError {
    /// HTTP 429 rate limit.
    #[error(
        "Provider rate-limited the request.\n\
         Why: {message}\n\
         Try: wait and retry ({}) or switch providers.",
        format_retry_after(.retry_after_secs)
    )]
    RateLimit {
        /// Provider message.
        message: String,
        /// Optional `Retry-After` seconds.
        retry_after_secs: Option<u64>,
    },

    /// HTTP 401/403 authentication failure.
    #[error(
        "Provider authentication failed.\n\
         Why: {message}\n\
         Try: check your API key environment variable."
    )]
    Auth {
        /// Error detail.
        message: String,
    },

    /// Transport/connection/timeout failure.
    #[error(
        "Network error communicating with provider.\n\
         Why: {message}\n\
         Try: verify base_url, network connectivity, or local server status."
    )]
    Network {
        /// Error detail.
        message: String,
    },

    /// HTTP 4xx client error.
    #[error(
        "Provider rejected the request.\n\
         Why: {message}\n\
         Try: verify model name, context size, and request parameters."
    )]
    BadRequest {
        /// Error detail.
        message: String,
    },

    /// HTTP 5xx server error.
    #[error(
        "Provider returned a server error.\n\
         Why: {message}\n\
         Try: retry shortly or fail over to another provider."
    )]
    Server {
        /// Error detail.
        message: String,
    },

    /// Cancelled via `CancellationToken`.
    #[error("Provider request was cancelled.")]
    Cancelled,

    /// Malformed SSE or JSON payload.
    #[error(
        "Failed to parse provider response.\n\
         Why: {message}\n\
         Try: check that the endpoint speaks the OpenAI chat-completions SSE protocol."
    )]
    Parse {
        /// Error detail.
        message: String,
    },
}
