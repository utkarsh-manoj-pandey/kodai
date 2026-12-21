//! Small-model planner and per-step fresh-context prompt builder (M04 §4, `PROMPT_TEMPLATES.md` §7–§9).

use futures_util::StreamExt;
use kodai_providers::{
    CompletionRequest, Grammar, LlmProvider, Message, ProviderError, Role, StreamEvent,
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::scaffold::sanitize_model_output;

/// Maximum plan steps permitted per task (`M04` §4).
pub const MAX_PLAN_STEPS: usize = 12;

/// One step in a structured execution checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    /// 1-indexed step identifier.
    pub id: usize,
    /// Short imperative title.
    pub title: String,
    /// Workspace-relative files in scope for this step.
    #[serde(default)]
    pub files: Vec<String>,
    /// Target symbol names for this step.
    #[serde(default)]
    pub symbols: Vec<String>,
    /// Verification description or command hint.
    #[serde(default)]
    pub verify: String,
}

/// Complete structured plan emitted by the planner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Ordered steps (capped to [`MAX_PLAN_STEPS`]).
    pub steps: Vec<PlanStep>,
    /// Key assumptions noted by the planner.
    #[serde(default)]
    pub assumptions: Vec<String>,
    /// Identified risks.
    #[serde(default)]
    pub risks: Vec<String>,
}

/// Hook invoked when self-repair retries are exhausted (escalation target implemented in M09).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscalationSignal {
    /// Step that got stuck.
    pub step: PlanStep,
    /// Summary of prior failed attempts.
    pub tried: Vec<String>,
    /// Latest trimmed verification/tool error.
    pub last_error: String,
}

/// JSON Schema for grammar-constrained planner decoding (`docs/PROMPT_TEMPLATES.md` §7).
#[must_use]
pub fn plan_json_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "required": ["steps"],
        "additionalProperties": false,
        "properties": {
            "steps": {
                "type": "array",
                "maxItems": MAX_PLAN_STEPS,
                "items": {
                    "type": "object",
                    "required": ["id", "title", "files", "symbols", "verify"],
                    "additionalProperties": false,
                    "properties": {
                        "id": { "type": "integer", "minimum": 1 },
                        "title": { "type": "string" },
                        "files": { "type": "array", "items": { "type": "string" } },
                        "symbols": { "type": "array", "items": { "type": "string" } },
                        "verify": { "type": "string" }
                    }
                }
            },
            "assumptions": { "type": "array", "items": { "type": "string" } },
            "risks": { "type": "array", "items": { "type": "string" } }
        }
    })
}

/// Render the planner prompt (§7).
#[must_use]
pub fn build_planner_prompt(goal: &str, repo_map: &str, max_steps: usize) -> String {
    let cap = max_steps.clamp(1, MAX_PLAN_STEPS);
    format!(
        "TASK: {goal}\n\n\
         Create a short plan to accomplish the task in at most {cap} steps.\n\
         Each step must be small enough to do with one or two edits and be verifiable.\n\n\
         Context (repo map):\n{repo_map}\n\n\
         Reply with JSON only:\n\
         {{\"steps\":[{{\"id\":1,\"title\":\"…\",\"files\":[\"…\"],\"symbols\":[\"…\"],\"verify\":\"how to check this step\"}}],\n\
           \"assumptions\":[\"…\"],\"risks\":[\"…\"]}}"
    )
}

/// Render the fresh-context step executor prompt (§8).
#[must_use]
pub fn build_step_prompt(
    step: &PlanStep,
    total_steps: usize,
    snippets: &str,
    recent_results: &str,
) -> String {
    let files = if step.files.is_empty() {
        "(discover via tools)".to_string()
    } else {
        step.files.join(", ")
    };
    format!(
        "CURRENT STEP ({}/{total_steps}): {}\n\
         Files in scope: {files}\n\
         How this step is verified: {}\n\n\
         Relevant code:\n{snippets}\n\n\
         Recent results:\n{recent_results}\n\n\
         Do the next action for this step using one tool call.",
        step.id, step.title, step.verify
    )
}

/// Render progressively more explicit self-repair prompts (§9).
#[must_use]
pub fn build_self_repair_prompt(
    attempt: u32,
    max_attempts: u32,
    trimmed_errors: &str,
    fresh_snippets: &str,
    tried: &[String],
) -> String {
    let mut prompt = format!(
        "VERIFICATION FAILED (attempt {attempt}/{max_attempts}) after your last edit.\n\n\
         {trimmed_errors}\n\n\
         Rules: fix ONLY what these errors indicate. Do not rewrite unrelated code.\n\
         Relevant current code:\n{fresh_snippets}"
    );
    if attempt >= 2 && !tried.is_empty() {
        prompt.push_str("\n\nYour previous attempts were:\n");
        for (i, t) in tried.iter().enumerate() {
            prompt.push_str(&format!("{}. {t}\n", i + 1));
        }
        prompt.push_str("Do not repeat them.");
    }
    prompt
}

/// Parse a [`Plan`] from raw model output (sanitizing `<think>` blocks, fences, and prose),
/// enforcing the [`MAX_PLAN_STEPS`] cap.
#[must_use]
pub fn parse_plan(raw: &str) -> Option<Plan> {
    let sanitized = sanitize_model_output(raw);
    let candidate = if let Ok(p) = serde_json::from_str::<Plan>(&sanitized.clean) {
        Some(p)
    } else {
        let start = sanitized.clean.find('{')?;
        let end = sanitized.clean.rfind('}')?;
        if end <= start {
            return None;
        }
        serde_json::from_str::<Plan>(&sanitized.clean[start..=end]).ok()
    }?;

    let mut plan = candidate;
    if plan.steps.is_empty() {
        return None;
    }
    plan.steps.truncate(MAX_PLAN_STEPS);
    for (idx, step) in plan.steps.iter_mut().enumerate() {
        step.id = idx + 1;
    }
    Some(plan)
}

/// Ask `provider` for a grammar-constrained plan checklist, falling back to a single-step
/// plan if the model emits unparseable garbage so the executor never crashes.
pub async fn generate_plan(
    provider: &dyn LlmProvider,
    goal: &str,
    repo_map: &str,
    max_steps: usize,
    cancellation: CancellationToken,
) -> Result<Plan, ProviderError> {
    let caps = provider.capabilities();
    let req = CompletionRequest {
        messages: vec![Message::text(
            Role::User,
            build_planner_prompt(goal, repo_map, max_steps),
        )],
        grammar: if caps.supports_grammar {
            Some(Grammar::JsonSchema(plan_json_schema().to_string()))
        } else {
            None
        },
        max_tokens: 768,
        temperature: 0.0,
        cancellation,
        ..CompletionRequest::default()
    };
    let mut stream = provider.complete(req).await?;
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        match ev? {
            StreamEvent::TextDelta(t) => text.push_str(&t),
            StreamEvent::Error(e) => return Err(ProviderError::Server { message: e }),
            StreamEvent::Done { .. } | StreamEvent::ToolCallDelta(_) | StreamEvent::Usage(_) => {}
        }
    }
    Ok(parse_plan(&text).unwrap_or_else(|| Plan {
        steps: vec![PlanStep {
            id: 1,
            title: goal.to_string(),
            files: Vec::new(),
            symbols: Vec::new(),
            verify: "Run available checks and verify goal is met".to_string(),
        }],
        assumptions: vec![
            "Planner output was unparseable; using single-step fallback.".to_string(),
        ],
        risks: Vec::new(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scaffold::{policy_for, sanitize_model_output, EditFormat, ModelFamily};
    use kodai_providers::CapabilityProfile;
    use kodai_testutil::{MockProvider, MockTurn};

    #[test]
    fn sanitize_strips_think_blocks_and_fences() {
        let raw = "<think>let me inspect first</think>\n```json\n{\"steps\":[{\"id\":1,\"title\":\"read\",\"files\":[\"a.rs\"],\"symbols\":[],\"verify\":\"ok\"}]}\n```";
        let out = sanitize_model_output(raw);
        assert_eq!(out.reasoning_blocks, vec!["let me inspect first"]);
        assert!(out.clean.starts_with('{'));

        let plan = parse_plan(raw).expect("parse plan");
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0].title, "read");
    }

    #[test]
    fn parse_plan_caps_steps_and_self_repair_escalates() {
        let steps_json: Vec<_> = (1..=20)
            .map(|i| {
                serde_json::json!({
                    "id": i,
                    "title": format!("step {i}"),
                    "files": [],
                    "symbols": [],
                    "verify": "ok"
                })
            })
            .collect();
        let raw = serde_json::json!({ "steps": steps_json }).to_string();
        let plan = parse_plan(&raw).expect("plan");
        assert_eq!(plan.steps.len(), MAX_PLAN_STEPS);

        let p1 = build_self_repair_prompt(1, 3, "err1", "fn a() {}", &[]);
        assert!(!p1.contains("previous attempts"));
        let p2 = build_self_repair_prompt(2, 3, "err2", "fn a() {}", &["changed line 3".into()]);
        assert!(p2.contains("previous attempts"));
        assert!(p2.contains("changed line 3"));
    }

    #[test]
    fn scaffold_dial_policies_and_model_families() {
        let cap = CapabilityProfile {
            context_window: 8192,
            supports_native_tools: false,
            supports_grammar: true,
            is_local: true,
            model: "qwen2.5-coder-7b".into(),
        };
        let low = policy_for(1, &cap);
        assert_eq!(low.edit_format, EditFormat::StructuralOnly);
        assert!(low.grammar_tools);
        assert!(low.fewshot_count > 0);
        assert_eq!(low.step_max_tokens, 600);

        let high = policy_for(10, &cap);
        assert_eq!(high.edit_format, EditFormat::Any);
        assert_eq!(high.fewshot_count, 0);
        assert_eq!(ModelFamily::detect("qwen2.5-coder-7b"), ModelFamily::Qwen);
        assert_eq!(ModelFamily::detect("DeepSeek-R1"), ModelFamily::DeepSeek);
        assert_eq!(ModelFamily::detect("custom-model"), ModelFamily::Generic);
    }

    #[tokio::test]
    async fn generate_plan_recovers_from_garbage_output() {
        let provider = MockProvider::new(vec![MockTurn::text("not json at all garbage {{{")]);
        let plan = generate_plan(
            &provider,
            "Fix bug",
            "src/lib.rs",
            6,
            CancellationToken::new(),
        )
        .await
        .expect("fallback plan");
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0].title, "Fix bug");
    }
}
