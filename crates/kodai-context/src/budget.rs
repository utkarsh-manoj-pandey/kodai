//! Per-section context budgeter (§8.1) and K18 Token X-ray accounting.

use kodai_providers::estimate_tokens;
use serde::{Deserialize, Serialize};

/// Standard prompt sections ordered per `08_context_and_memory.md` §8.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    /// Fixed system prompt + tool specs (stable prefix, non-evictable).
    SystemPrompt,
    /// `KODAI.md` / `AGENTS.md` project instructions (capped, stable prefix).
    ProjectInstructions,
    /// Lesson Ledger entries (K12).
    Lessons,
    /// Signatures-only repo map.
    RepoMap,
    /// Retrieved code snippets for the active step.
    Snippets,
    /// Compacted conversation history.
    History,
    /// Latest tool outputs (evictable/truncatable).
    ToolOutputs,
}

/// One accounted section inside [`ContextBudget`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetEntry {
    /// Section category.
    pub kind: SectionKind,
    /// Human-readable label.
    pub label: String,
    /// Content stored (already capped to section max).
    pub content: String,
    /// Estimated tokens used.
    pub tokens: usize,
    /// Maximum tokens allocated to this section.
    pub cap_tokens: usize,
    /// Whether the budgeter may evict this entry when total exceeds limit.
    pub evictable: bool,
}

/// Enforces hard token caps per section and globally (`ctx_window - reserve_for_output`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextBudget {
    /// Total model context window in tokens.
    pub ctx_window: usize,
    /// Always reserved for model output generation.
    pub reserve_for_output: usize,
    /// Accounted sections.
    pub entries: Vec<BudgetEntry>,
}

impl ContextBudget {
    /// Create a new budgeter for `ctx_window` with `reserve_for_output` held back.
    #[must_use]
    pub fn new(ctx_window: usize, reserve_for_output: usize) -> Self {
        Self {
            ctx_window,
            reserve_for_output: reserve_for_output.min(ctx_window / 2),
            entries: Vec::new(),
        }
    }

    /// Default proportional section cap for `kind` given the usable prompt budget.
    #[must_use]
    pub fn default_cap_for(&self, kind: SectionKind) -> usize {
        let usable = self.usable_tokens();
        match kind {
            SectionKind::SystemPrompt => (usable * 15 / 100).max(256),
            SectionKind::ProjectInstructions => (usable * 8 / 100).max(128),
            SectionKind::Lessons => (usable * 5 / 100).clamp(64, 300),
            SectionKind::RepoMap => (usable * 15 / 100).max(128),
            SectionKind::Snippets => (usable * 32 / 100).max(256),
            SectionKind::History => (usable * 12 / 100).max(128),
            SectionKind::ToolOutputs => (usable * 13 / 100).max(128),
        }
    }

    /// Maximum tokens usable for input prompt (`ctx_window - reserve_for_output`).
    #[must_use]
    pub fn usable_tokens(&self) -> usize {
        self.ctx_window.saturating_sub(self.reserve_for_output)
    }

    /// Total estimated tokens currently occupied.
    #[must_use]
    pub fn used_tokens(&self) -> usize {
        self.entries.iter().map(|e| e.tokens).sum()
    }

    /// Add a section, truncating to its `cap_tokens` and evicting lowest-priority evictable
    /// entries until the global usable limit is respected.
    pub fn push(
        &mut self,
        kind: SectionKind,
        label: impl Into<String>,
        raw_content: &str,
        cap_override: Option<usize>,
        evictable: bool,
    ) {
        let cap = cap_override.unwrap_or_else(|| self.default_cap_for(kind));
        let capped_text = trim_to_token_cap(raw_content, cap);
        let tokens = estimate_tokens(&capped_text).tokens;
        self.entries.push(BudgetEntry {
            kind,
            label: label.into(),
            content: capped_text,
            tokens,
            cap_tokens: cap,
            evictable,
        });
        self.enforce_global_limit();
    }

    /// Evict evictable sections (oldest ToolOutputs -> History -> Snippets -> RepoMap -> Lessons)
    /// until `used_tokens() <= usable_tokens()`.
    fn enforce_global_limit(&mut self) {
        let priority = [
            SectionKind::ToolOutputs,
            SectionKind::History,
            SectionKind::Snippets,
            SectionKind::RepoMap,
            SectionKind::Lessons,
            SectionKind::ProjectInstructions,
            SectionKind::SystemPrompt,
        ];
        let limit = self.usable_tokens();
        for kind in priority {
            if self.used_tokens() <= limit {
                break;
            }
            let mut idx = 0;
            while idx < self.entries.len() && self.used_tokens() > limit {
                if self.entries[idx].evictable && self.entries[idx].kind == kind {
                    self.entries.remove(idx);
                } else {
                    idx += 1;
                }
            }
        }

        // Last resort: trim the last evictable entry to fit strictly.
        if self.used_tokens() > limit {
            let excess = self.used_tokens() - limit;
            if let Some(last) = self.entries.iter_mut().rev().find(|e| e.evictable) {
                let target = last.tokens.saturating_sub(excess);
                last.content = trim_to_token_cap(&last.content, target);
                last.tokens = estimate_tokens(&last.content).tokens;
            }
        }
    }

    /// Render a compact Token X-ray summary table (basis for K18).
    #[must_use]
    pub fn xray_summary(&self) -> String {
        let mut out = format!(
            "Context budget: {}/{} tokens used (reserved for output: {})\n",
            self.used_tokens(),
            self.usable_tokens(),
            self.reserve_for_output
        );
        for e in &self.entries {
            let ev = if e.evictable { "evictable" } else { "pinned" };
            out.push_str(&format!(
                "  - {:<20} {:>5}/{:<5} tok [{}] ({})\n",
                format!("{:?}", e.kind),
                e.tokens,
                e.cap_tokens,
                ev,
                e.label
            ));
        }
        out
    }
}

/// Trim `text` so its estimated token count does not exceed `max_tokens`.
#[must_use]
pub fn trim_to_token_cap(text: &str, max_tokens: usize) -> String {
    if max_tokens == 0 {
        return String::new();
    }
    if estimate_tokens(text).tokens <= max_tokens {
        return text.to_string();
    }
    // Conservative chars/3.5 inverse -> ~3 chars per token leaves headroom.
    let approx_chars = max_tokens.saturating_mul(3);
    let marker = "\n[… truncated to fit token budget …]";
    let keep = approx_chars.saturating_sub(marker.len());
    let mut end = 0usize;
    for (count, (byte_idx, ch)) in text.char_indices().enumerate() {
        if count >= keep {
            break;
        }
        end = byte_idx + ch.len_utf8();
    }
    let mut out = text[..end].to_string();
    out.push_str(marker);
    out
}
