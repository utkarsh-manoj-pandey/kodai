//! LLM provider trait, shared request/stream types, SSE parser, and OpenAI-compatible client.

#![forbid(unsafe_code)]

pub mod openai_compat;
pub mod sse;
pub mod types;

use std::pin::Pin;

use async_trait::async_trait;
use futures_util::Stream;

pub use openai_compat::{is_loopback_url, OpenAiCompatConfig, OpenAiCompatProvider};
pub use types::{
    CapabilityProfile, CompletionRequest, Grammar, HealthStatus, Message, ProviderError, Role,
    StreamEvent, TokenCount, ToolCall, ToolCallDelta, ToolSpec, Usage,
};

/// Boxed stream of [`StreamEvent`] items returned by [`LlmProvider::complete`].
pub type CompletionStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>;

/// Conservative approximate token counter (`chars / 3.5`, rounded up).
///
/// This is a rough heuristic geared toward English prose. CJK text, dense code,
/// and heavy punctuation often tokenize to more tokens than this estimate
/// (sometimes 1–2 tokens per CJK character or punctuation symbol).
///
/// Clearly flagged with `approximate: true` so callers know this is an estimate
/// when a provider-native tokenizer is unavailable; callers enforcing strict
/// context budgets should keep a safety margin.
#[must_use]
pub fn estimate_tokens(text: &str) -> TokenCount {
    let chars = text.chars().count();
    let tokens = ((chars as f64) / 3.5).ceil() as usize;
    TokenCount {
        tokens,
        approximate: true,
    }
}

/// Unified interface implemented by all local and cloud LLM providers.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Stable provider identifier (e.g. `"local"`, `"openai-compat"`).
    fn id(&self) -> &str;

    /// Static or exam-derived capability profile.
    fn capabilities(&self) -> &CapabilityProfile;

    /// Start a streaming completion request.
    async fn complete(&self, req: CompletionRequest) -> Result<CompletionStream, ProviderError>;

    /// Count or conservatively estimate tokens for `text`.
    async fn count_tokens(&self, text: &str) -> Result<TokenCount, ProviderError>;

    /// Probe provider reachability and readiness.
    async fn health(&self) -> HealthStatus;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conservative_token_estimator_rounds_up_and_flags_approximate() {
        let empty = estimate_tokens("");
        assert_eq!(empty.tokens, 0);
        assert!(empty.approximate);

        let short = estimate_tokens("hello world!"); // 12 chars -> ceil(12/3.5) = 4
        assert_eq!(short.tokens, 4);
        assert!(short.approximate);
    }
}
