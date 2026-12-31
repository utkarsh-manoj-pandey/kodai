//! K3 Scaffold Dial v1, model-family prompt templates, TOML capability profiles,
//! token-capped few-shot injection, and model output sanitation.

use std::path::Path;

use kodai_providers::CapabilityProfile;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum tokens allowed for injected few-shot examples at low dial.
pub const MAX_FEWSHOT_TOKENS: usize = 260;

/// Supported edit formats ranked by reliability for small models (§7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditFormat {
    /// Structural intent DSL only (K4).
    StructuralOnly,
    /// Structural intent first, search/replace fallback.
    StructuralOrSearchReplace,
    /// Structural, search/replace, or compact unified diff.
    AnyWithUdiff,
    /// Any edit format including whole-file rewrite for small files.
    Any,
}

/// How frequently K17 tiered verification runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyCadence {
    /// After every single edit.
    EveryEdit,
    /// After a batch of edits in a step.
    PerEditBatch,
    /// At the end of each plan step.
    PerStep,
    /// At milestone / finish boundary.
    PerMilestone,
}

/// Concrete scaffolding knobs produced by [`policy_for`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScaffoldPolicy {
    /// Active dial level (`0..=10`).
    pub dial: u8,
    /// Max tokens generated per agent step.
    pub step_max_tokens: u32,
    /// Allowed edit format tier.
    pub edit_format: EditFormat,
    /// Whether grammar/JSON-schema constrained tool decoding is forced.
    pub grammar_tools: bool,
    /// Verification cadence.
    pub verify_every: VerifyCadence,
    /// Approximate input context target for per-step fresh contexts.
    pub ctx_budget_tokens: usize,
    /// Whether few-shot examples are injected (capped at [`MAX_FEWSHOT_TOKENS`]).
    pub fewshot_count: u8,
    /// Whether parallel tool calls are allowed.
    pub parallel_tools: bool,
    /// Max files scoped per step.
    pub max_files_per_step: usize,
}

/// Map a static dial (`0..=10`) and [`CapabilityProfile`] into a [`ScaffoldPolicy`] (03c K3).
#[must_use]
pub fn policy_for(dial: u8, profile: &CapabilityProfile) -> ScaffoldPolicy {
    let clamped = dial.min(10);
    let ctx_cap = profile.context_window.max(2_048);
    let (
        step_max_tokens,
        edit_format,
        grammar_tools,
        verify_every,
        fewshot_count,
        parallel_tools,
        max_files_per_step,
    ) = match clamped {
        0..=2 => (
            600,
            EditFormat::StructuralOnly,
            profile.supports_grammar || !profile.supports_native_tools,
            VerifyCadence::EveryEdit,
            2,
            false,
            1,
        ),
        3..=5 => (
            1200,
            EditFormat::StructuralOrSearchReplace,
            profile.supports_grammar || !profile.supports_native_tools,
            VerifyCadence::PerEditBatch,
            1,
            false,
            3,
        ),
        6..=8 => (
            3000,
            EditFormat::AnyWithUdiff,
            !profile.supports_native_tools && profile.supports_grammar,
            VerifyCadence::PerStep,
            0,
            false,
            6,
        ),
        _ => (
            8000,
            EditFormat::Any,
            false,
            VerifyCadence::PerMilestone,
            0,
            profile.supports_native_tools,
            12,
        ),
    };

    let ctx_budget_tokens = ctx_cap.saturating_sub(step_max_tokens as usize);
    ScaffoldPolicy {
        dial: clamped,
        step_max_tokens,
        edit_format,
        grammar_tools,
        verify_every,
        ctx_budget_tokens,
        fewshot_count,
        parallel_tools,
        max_files_per_step,
    }
}

/// Known model families for prompt adaptation and quirk sanitation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelFamily {
    /// Qwen / Qwen2.5-Coder.
    Qwen,
    /// DeepSeek / DeepSeek-Coder / R1.
    DeepSeek,
    /// Llama 3 / CodeLlama.
    Llama,
    /// Mistral / Codestral.
    Mistral,
    /// Gemma / CodeGemma.
    Gemma,
    /// Phi-3 / Phi-4.
    Phi,
    /// Fallback generic template.
    Generic,
}

impl ModelFamily {
    /// Detect model family from model identifier or GGUF architecture string.
    #[must_use]
    pub fn detect(model_name: &str) -> Self {
        let lower = model_name.to_ascii_lowercase();
        if lower.contains("qwen") {
            Self::Qwen
        } else if lower.contains("deepseek") {
            Self::DeepSeek
        } else if lower.contains("llama") {
            Self::Llama
        } else if lower.contains("mistral") || lower.contains("codestral") {
            Self::Mistral
        } else if lower.contains("gemma") {
            Self::Gemma
        } else if lower.contains("phi") {
            Self::Phi
        } else {
            Self::Generic
        }
    }

    /// Family-specific concise guidance appended to the stable prompt prefix (never volatile).
    #[must_use]
    pub const fn system_hint(self) -> &'static str {
        match self {
            Self::Qwen => {
                "Output exact JSON matching the requested schema with no extra explanation."
            }
            Self::DeepSeek => {
                "Avoid lengthy reasoning before tool calls; emit one valid JSON object directly."
            }
            Self::Llama => "Do not wrap JSON in commentary. Emit exactly one valid JSON tool call.",
            Self::Mistral => {
                "Follow the exact field names in the tool schema. One action per turn."
            }
            Self::Gemma => "Keep responses concise and emit only the requested tool call JSON.",
            Self::Phi => {
                "Read the target file before editing and keep each edit minimal and exact."
            }
            Self::Generic => "Emit one valid tool call per turn and keep edits minimal.",
        }
    }

    /// Return token-capped canonical few-shot examples when `policy.fewshot_count > 0`.
    #[must_use]
    pub fn few_shot_examples(self, count: u8) -> &'static str {
        match count {
            0 => "",
            1 => {
                "EXAMPLE:\n\
                 {\"tool\":\"edit\",\"args\":{\"op\":\"replace_symbol_body\",\"file\":\"src/lib.rs\",\"symbol\":\"add\",\"new_body\":\"a + b\"}}"
            }
            _ => {
                "EXAMPLES:\n\
                 1) {\"tool\":\"read_symbol\",\"args\":{\"path\":\"src/lib.rs\",\"symbol\":\"add\"}}\n\
                 2) {\"tool\":\"edit\",\"args\":{\"op\":\"replace_symbol_body\",\"file\":\"src/lib.rs\",\"symbol\":\"add\",\"new_body\":\"a + b\"}}"
            }
        }
    }
}

/// Optional TOML-persisted capability profile override (`profiles/<model>.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelProfileFile {
    /// Model identifier.
    pub model: String,
    /// Explicit model family (auto-detected if omitted).
    pub family: Option<ModelFamily>,
    /// Effective context window.
    #[serde(default = "default_ctx")]
    pub context_window: usize,
    /// Supports native tool calling.
    #[serde(default)]
    pub supports_native_tools: bool,
    /// Supports grammar-constrained JSON output.
    #[serde(default = "default_true")]
    pub supports_grammar: bool,
    /// Local (no external egress).
    #[serde(default = "default_true")]
    pub is_local: bool,
    /// Default static scaffold dial (`0..=10`).
    #[serde(default = "default_dial")]
    pub default_dial: u8,
}

fn default_ctx() -> usize {
    16_384
}

fn default_true() -> bool {
    true
}

fn default_dial() -> u8 {
    4
}

/// Errors loading a [`ModelProfileFile`].
#[derive(Debug, Error)]
pub enum ProfileError {
    /// IO read error.
    #[error("Could not read model profile: {0}")]
    Io(#[from] std::io::Error),
    /// TOML parse error.
    #[error("Invalid model profile TOML: {0}")]
    Toml(#[from] toml::de::Error),
}

impl ModelProfileFile {
    /// Load a capability profile TOML file from disk.
    pub fn load(path: &Path) -> Result<Self, ProfileError> {
        let raw = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&raw)?)
    }

    /// Convert to [`kodai_providers::CapabilityProfile`].
    #[must_use]
    pub fn to_capabilities(&self) -> CapabilityProfile {
        CapabilityProfile {
            context_window: self.context_window,
            supports_native_tools: self.supports_native_tools,
            supports_grammar: self.supports_grammar,
            is_local: self.is_local,
            model: self.model.clone(),
        }
    }

    /// Resolve effective [`ModelFamily`].
    #[must_use]
    pub fn resolved_family(&self) -> ModelFamily {
        self.family
            .unwrap_or_else(|| ModelFamily::detect(&self.model))
    }
}

/// Result of sanitizing raw model text before parsing tool calls or JSON plans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedOutput {
    /// Stripped text ready for JSON/tool parsing.
    pub clean: String,
    /// Extracted `<think>…</think>` / reasoning blocks preserved for logs (never parsed).
    pub reasoning_blocks: Vec<String>,
}

/// Strip `<think>...</think>` blocks, markdown code fences, and surrounding chatter.
#[must_use]
pub fn sanitize_model_output(raw: &str) -> SanitizedOutput {
    let mut reasoning_blocks = Vec::new();
    let mut without_think = String::with_capacity(raw.len());
    let mut rest = raw;

    while let Some(open) = find_tag_ci(rest, "<think>") {
        without_think.push_str(&rest[..open]);
        let after_open = &rest[open + "<think>".len()..];
        if let Some(close) = find_tag_ci(after_open, "</think>") {
            reasoning_blocks.push(after_open[..close].trim().to_string());
            rest = &after_open[close + "</think>".len()..];
        } else {
            // Unclosed thinking tag (truncated stream) — preserve remainder as reasoning.
            reasoning_blocks.push(after_open.trim().to_string());
            rest = "";
            break;
        }
    }
    without_think.push_str(rest);

    let trimmed = without_think.trim();
    let unfenced = strip_outer_markdown_fence(trimmed);
    SanitizedOutput {
        clean: unfenced.trim().to_string(),
        reasoning_blocks,
    }
}

fn find_tag_ci(haystack: &str, tag: &str) -> Option<usize> {
    haystack
        .to_ascii_lowercase()
        .find(&tag.to_ascii_lowercase())
}

fn strip_outer_markdown_fence(s: &str) -> &str {
    if let Some(after_start) = s.strip_prefix("```") {
        // Skip optional language identifier (`json`, `rust`, etc.) on first line.
        let body_start = after_start.find('\n').map_or(0, |i| i + 1);
        let body = &after_start[body_start..];
        if let Some(end) = body.rfind("```") {
            return body[..end].trim();
        }
        return body.trim();
    }
    // Extract fenced JSON block (case-insensitive) or generic fence if chatter precedes/follows it.
    let lower = s.to_ascii_lowercase();
    if let Some(fence_pos) = lower.find("```json") {
        let after = &s[fence_pos + "```json".len()..];
        if let Some(end) = after.find("```") {
            return after[..end].trim();
        }
    }
    if let Some(fence_pos) = s.find("```") {
        let after_start = &s[fence_pos + 3..];
        let body_start = after_start.find('\n').map_or(0, |i| i + 1);
        let body = &after_start[body_start..];
        if let Some(end) = body.find("```") {
            return body[..end].trim();
        }
    }
    s
}
