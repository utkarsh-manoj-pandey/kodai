//! Test utilities: deterministic `MockProvider`, fixtures, and fake helpers.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kodai_providers::{
    estimate_tokens, CapabilityProfile, CompletionRequest, CompletionStream, HealthStatus,
    LlmProvider, ProviderError, StreamEvent, TokenCount, ToolCallDelta,
};

/// A scripted response item returned by [`MockProvider`].
#[derive(Debug, Clone)]
pub enum MockTurn {
    /// Emit a sequence of [`StreamEvent`]s (with optional per-event delay).
    Events {
        /// Events to stream.
        events: Vec<StreamEvent>,
        /// Optional delay before emitting.
        delay: Duration,
    },
    /// Return a [`ProviderError`] immediately from `complete()`.
    Fail(String),
}

impl MockTurn {
    /// Convenience constructor for a plain text assistant reply.
    #[must_use]
    pub fn text(content: impl Into<String>) -> Self {
        Self::Events {
            events: vec![
                StreamEvent::TextDelta(content.into()),
                StreamEvent::Done {
                    reason: "stop".to_string(),
                },
            ],
            delay: Duration::ZERO,
        }
    }

    /// Convenience constructor for a single native tool call reply.
    #[must_use]
    pub fn tool_call(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments_json: impl Into<String>,
    ) -> Self {
        Self::Events {
            events: vec![
                StreamEvent::ToolCallDelta(ToolCallDelta {
                    index: 0,
                    id: Some(id.into()),
                    name: Some(name.into()),
                    arguments_delta: arguments_json.into(),
                }),
                StreamEvent::Done {
                    reason: "tool_calls".to_string(),
                },
            ],
            delay: Duration::ZERO,
        }
    }
}

/// Deterministic mock [`LlmProvider`] for unit and integration tests.
#[derive(Debug, Clone)]
pub struct MockProvider {
    id: String,
    caps: CapabilityProfile,
    turns: Arc<Mutex<VecDeque<MockTurn>>>,
    recorded_requests: Arc<Mutex<Vec<CompletionRequest>>>,
}

impl MockProvider {
    /// Create a [`MockProvider`] with scripted turns.
    #[must_use]
    pub fn new(turns: Vec<MockTurn>) -> Self {
        Self {
            id: "mock".to_string(),
            caps: CapabilityProfile {
                context_window: 16_384,
                supports_native_tools: true,
                supports_grammar: true,
                is_local: true,
                model: "mock-7b".to_string(),
            },
            turns: Arc::new(Mutex::new(VecDeque::from(turns))),
            recorded_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Return all [`CompletionRequest`]s received by this mock.
    #[must_use]
    pub fn requests(&self) -> Vec<CompletionRequest> {
        self.recorded_requests
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl LlmProvider for MockProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> &CapabilityProfile {
        &self.caps
    }

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionStream, ProviderError> {
        if req.cancellation.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }

        self.recorded_requests
            .lock()
            .map_err(|_| ProviderError::Server {
                message: "mock recorded_requests mutex poisoned".to_string(),
            })?
            .push(req.clone());

        let next = self
            .turns
            .lock()
            .map_err(|_| ProviderError::Server {
                message: "mock turns mutex poisoned".to_string(),
            })?
            .pop_front()
            .unwrap_or_else(|| MockTurn::text("No more scripted turns."));

        match next {
            MockTurn::Fail(msg) => Err(ProviderError::Server { message: msg }),
            MockTurn::Events { events, delay } => {
                let cancel = req.cancellation;
                let stream = futures_util::stream::unfold(
                    (VecDeque::from(events), delay, cancel, false),
                    |(mut q, delay, cancel, finished)| async move {
                        if finished {
                            return None;
                        }
                        if cancel.is_cancelled() {
                            return Some((Err(ProviderError::Cancelled), (q, delay, cancel, true)));
                        }
                        let ev = q.pop_front()?;
                        if !delay.is_zero() {
                            tokio::select! {
                                _ = cancel.cancelled() => {
                                    return Some((
                                        Err(ProviderError::Cancelled),
                                        (q, delay, cancel, true),
                                    ));
                                }
                                _ = tokio::time::sleep(delay) => {}
                            }
                        }
                        Some((Ok(ev), (q, delay, cancel, false)))
                    },
                );
                Ok(Box::pin(stream))
            }
        }
    }

    async fn count_tokens(&self, text: &str) -> Result<TokenCount, ProviderError> {
        Ok(estimate_tokens(text))
    }

    async fn health(&self) -> HealthStatus {
        HealthStatus::Healthy {
            detail: "mock provider ready".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use kodai_providers::{Message, Role};

    #[tokio::test]
    async fn mock_provider_streams_scripted_turns() {
        let mock = MockProvider::new(vec![MockTurn::text("hello")]);
        let mut s = mock
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                ..Default::default()
            })
            .await
            .expect("complete");
        let first = s.next().await.expect("first").expect("ok");
        assert_eq!(first, StreamEvent::TextDelta("hello".to_string()));
        assert_eq!(mock.requests().len(), 1);
    }

    #[tokio::test]
    async fn mock_provider_terminates_stream_after_cancellation() {
        let mock = MockProvider::new(vec![MockTurn::Events {
            events: vec![
                StreamEvent::TextDelta("a".to_string()),
                StreamEvent::TextDelta("b".to_string()),
                StreamEvent::Done {
                    reason: "stop".to_string(),
                },
            ],
            delay: Duration::ZERO,
        }]);
        let cancel = kodai_providers::CompletionRequest::default().cancellation;
        let mut s = mock
            .complete(CompletionRequest {
                messages: vec![Message::text(Role::User, "hi")],
                cancellation: cancel.clone(),
                ..Default::default()
            })
            .await
            .expect("complete");

        let first = s.next().await.expect("first").expect("ok");
        assert_eq!(first, StreamEvent::TextDelta("a".to_string()));
        cancel.cancel();

        let second = s.next().await.expect("cancelled item");
        assert!(matches!(second, Err(ProviderError::Cancelled)));
        assert!(
            s.next().await.is_none(),
            "stream must terminate cleanly after yielding Cancelled"
        );
    }
}
