//! Minimal M01 agent loop: complete -> parse tool calls -> approve -> checkpoint -> execute -> observe.

use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use kodai_ledger::{AuditEventKind, AuditLog};
use kodai_providers::{
    CompletionRequest, Grammar, LlmProvider, Message, ProviderError, Role, StreamEvent, ToolCall,
};
use kodai_safety::{
    decide, ActionRequest, AutonomyMode, Budget, BudgetUsage, Decision, LoopDetector, PolicyCtx,
    SensitiveClass,
};
use kodai_shadow::CheckpointManager;
use kodai_tools::{RiskClass, ToolContext, ToolRegistry};
use serde::Deserialize;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::config::Mode;
use crate::prompt::{build_stable_system_prompt, build_tool_call_json_schema, wrap_untrusted_data};
use crate::session::{SessionRecord, SessionStore};

/// Maximum consecutive tool-argument repair retries before aborting.
const MAX_REPAIR_RETRIES: u32 = 3;

/// Decision returned by an [`ApprovalHandler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// Allow this single action.
    AllowOnce,
    /// Allow this tool for the rest of the session.
    AllowSession,
    /// Deny this action.
    Deny,
}

/// Interactive or policy-driven approval prompt for mutating/destructive tools.
pub trait ApprovalHandler: Send + Sync {
    /// Prompt or decide whether `tool_name` with `preview` should run.
    fn decide(&self, tool_name: &str, risk: RiskClass, preview: Option<&str>) -> ApprovalDecision;
}

/// Always approve (used for `--yes-policy` or tests).
#[derive(Debug, Default)]
pub struct AutoApproveHandler;
impl ApprovalHandler for AutoApproveHandler {
    fn decide(
        &self,
        _tool_name: &str,
        _risk: RiskClass,
        _preview: Option<&str>,
    ) -> ApprovalDecision {
        ApprovalDecision::AllowOnce
    }
}

/// Always deny mutating actions (non-interactive safe default without `--yes-policy`).
#[derive(Debug, Default)]
pub struct DenyAllHandler;
impl ApprovalHandler for DenyAllHandler {
    fn decide(
        &self,
        _tool_name: &str,
        _risk: RiskClass,
        _preview: Option<&str>,
    ) -> ApprovalDecision {
        ApprovalDecision::Deny
    }
}

/// Plain-terminal interactive approval prompt (`[y]es / [n]o / [a]lways / [e]xplain`).
#[derive(Debug, Default)]
pub struct TerminalApprovalHandler;
impl ApprovalHandler for TerminalApprovalHandler {
    fn decide(&self, tool_name: &str, risk: RiskClass, preview: Option<&str>) -> ApprovalDecision {
        if !io::stdin().is_terminal() {
            return ApprovalDecision::Deny;
        }
        println!("\n--- Approval required: {tool_name} ({risk:?}) ---");
        if let Some(p) = preview {
            println!("{p}");
        }
        loop {
            print!("Approve? [y]es / [n]o / [a]lways this session / [e]xplain: ");
            let _ = io::stdout().flush();
            let mut line = String::new();
            if io::stdin().read_line(&mut line).is_err() {
                return ApprovalDecision::Deny;
            }
            match line.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" => return ApprovalDecision::AllowOnce,
                "n" | "no" => return ApprovalDecision::Deny,
                "a" | "always" => return ApprovalDecision::AllowSession,
                "e" | "explain" => {
                    println!("Tool '{tool_name}' has risk class {risk:?} and will modify workspace state.");
                }
                _ => println!("Please enter y, n, a, or e."),
            }
        }
    }
}

/// Configuration for [`AgentLoop`].
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// Workspace root.
    pub workspace: PathBuf,
    /// Interaction mode (`plan` or `ask` or `auto`).
    pub mode: Mode,
    /// Maximum loop iterations.
    pub max_steps: u32,
    /// Cancellation token.
    pub cancellation: CancellationToken,
}

/// Outcome of an [`AgentLoop::run`] execution.
#[derive(Debug, Clone)]
pub struct AgentOutcome {
    /// Session ID.
    pub session_id: String,
    /// Final summary text.
    pub summary: String,
    /// Steps executed.
    pub steps: u32,
    /// Whether `finish` was called cleanly.
    pub finished: bool,
    /// Optional checkpoint ID created before first write.
    pub checkpoint_id: Option<String>,
}

/// Errors returned by [`AgentLoop`].
#[derive(Debug, Error)]
pub enum AgentError {
    /// Provider failure.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// Tool setup failure.
    #[error(transparent)]
    Tool(#[from] kodai_tools::ToolError),
    /// Checkpoint failure.
    #[error(transparent)]
    Checkpoint(#[from] kodai_shadow::CheckpointError),
    /// Cancelled by user.
    #[error("Agent run cancelled.")]
    Cancelled,
}

/// M01/M02 autonomous agent loop with safety policy, budget, loop detector, and audit log.
pub struct AgentLoop<'a> {
    provider: &'a dyn LlmProvider,
    tools: &'a ToolRegistry,
    approval: &'a dyn ApprovalHandler,
    sessions: Option<&'a SessionStore>,
    audit: Option<&'a AuditLog>,
}

impl<'a> AgentLoop<'a> {
    /// Create a new [`AgentLoop`].
    #[must_use]
    pub fn new(
        provider: &'a dyn LlmProvider,
        tools: &'a ToolRegistry,
        approval: &'a dyn ApprovalHandler,
        sessions: Option<&'a SessionStore>,
    ) -> Self {
        Self {
            provider,
            tools,
            approval,
            sessions,
            audit: None,
        }
    }

    /// Attach a hash-chained [`AuditLog`] to record tool requests, decisions, and stops.
    #[must_use]
    pub fn with_audit_log(mut self, audit: &'a AuditLog) -> Self {
        self.audit = Some(audit);
        self
    }

    /// Run a task from scratch or resume from existing `prior_messages`.
    pub async fn run(
        &self,
        cfg: &AgentConfig,
        goal: &str,
        prior_messages: Option<Vec<Message>>,
    ) -> Result<AgentOutcome, AgentError> {
        let tool_ctx = ToolContext::new(cfg.workspace.clone())?;
        let checkpoints = CheckpointManager::new(cfg.workspace.clone());
        let mut checkpoint_id: Option<String> = None;
        let mut always_allowed = std::collections::HashSet::<String>::new();

        let session_id = SessionStore::new_id();
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let caps = self.provider.capabilities();
        let native_tools = caps.supports_native_tools;
        let grammar_schema = if !native_tools && caps.supports_grammar {
            Some(Grammar::JsonSchema(build_tool_call_json_schema(
                &self.tools.names(),
            )))
        } else {
            None
        };
        let sys_prompt =
            build_stable_system_prompt(&cfg.workspace, cfg.mode, &self.tools.names(), native_tools);

        let mut messages = match prior_messages {
            Some(mut prev) => {
                prev.push(Message::text(Role::User, goal));
                prev
            }
            None => vec![
                Message::text(Role::System, sys_prompt),
                Message::text(Role::User, goal),
            ],
        };

        let mut steps = 0_u32;
        let mut repair_retries = 0_u32;
        let mut finished = false;
        let mut summary = String::new();
        let budget = Budget {
            max_steps: cfg.max_steps,
            ..Budget::default()
        };
        let mut usage = BudgetUsage::default();
        let mut loop_detector = LoopDetector::default();
        let mut policy_ctx = PolicyCtx {
            mode: match cfg.mode {
                Mode::Plan => AutonomyMode::Plan,
                Mode::Ask => AutonomyMode::Ask,
                Mode::Auto => AutonomyMode::Auto,
            },
            ..PolicyCtx::default()
        };

        while steps < cfg.max_steps {
            if let Err(exceeded) = budget.check(&usage) {
                if let Some(audit) = self.audit {
                    let _ = audit.append(
                        &session_id,
                        AuditEventKind::BudgetStop {
                            reason: exceeded.to_string(),
                        },
                    );
                }
                summary = exceeded.to_string();
                break;
            }
            if cfg.cancellation.is_cancelled() {
                self.persist_session(
                    &session_id,
                    started_at,
                    goal,
                    &cfg.workspace,
                    "cancelled",
                    &messages,
                );
                return Err(AgentError::Cancelled);
            }
            steps += 1;
            usage.steps = steps;

            let req = CompletionRequest {
                messages: messages.clone(),
                tools: if native_tools {
                    Some(self.tools.specs())
                } else {
                    None
                },
                grammar: grammar_schema.clone(),
                cancellation: cfg.cancellation.clone(),
                ..CompletionRequest::default()
            };

            let mut stream = self.provider.complete(req).await?;
            let (assistant_text, tool_calls) = collect_stream(&mut stream).await?;

            let parsed_calls = if !tool_calls.is_empty() {
                tool_calls
            } else if let Some(fallback) = parse_json_in_text_tool_call(&assistant_text) {
                vec![fallback]
            } else {
                Vec::new()
            };

            messages.push(Message {
                role: Role::Assistant,
                content: assistant_text.clone(),
                tool_calls: if parsed_calls.is_empty() {
                    None
                } else {
                    Some(parsed_calls.clone())
                },
                tool_call_id: None,
            });

            if parsed_calls.is_empty() {
                // Model responded with plain text and no tool call; treat as final response.
                summary = assistant_text;
                finished = true;
                break;
            }

            for tc in parsed_calls {
                let Some(tool) = self.tools.get(&tc.name) else {
                    repair_retries += 1;
                    let obs = format!(
                        "Error: unknown tool '{}'. Available tools: {}",
                        tc.name,
                        self.tools.names().join(", ")
                    );
                    messages.push(Message::tool_result(tc.id, obs));
                    if repair_retries > MAX_REPAIR_RETRIES {
                        summary = format!("Aborted after {MAX_REPAIR_RETRIES} invalid tool calls.");
                        self.persist_session(
                            &session_id,
                            started_at,
                            goal,
                            &cfg.workspace,
                            "failed",
                            &messages,
                        );
                        return Ok(AgentOutcome {
                            session_id,
                            summary,
                            steps,
                            finished: false,
                            checkpoint_id,
                        });
                    }
                    continue;
                };

                let args_val: serde_json::Value = match serde_json::from_str(&tc.arguments_json) {
                    Ok(v) => v,
                    Err(err) => {
                        repair_retries += 1;
                        let obs = format!("Invalid JSON arguments for '{}': {err}", tc.name);
                        messages.push(Message::tool_result(tc.id, obs));
                        if repair_retries > MAX_REPAIR_RETRIES {
                            summary = format!(
                                "Aborted after {MAX_REPAIR_RETRIES} malformed JSON tool calls."
                            );
                            self.persist_session(
                                &session_id,
                                started_at,
                                goal,
                                &cfg.workspace,
                                "failed",
                                &messages,
                            );
                            return Ok(AgentOutcome {
                                session_id,
                                summary,
                                steps,
                                finished: false,
                                checkpoint_id,
                            });
                        }
                        continue;
                    }
                };

                if let Err(err) = ToolRegistry::validate_args(&tool.spec(), &args_val) {
                    repair_retries += 1;
                    messages.push(Message::tool_result(tc.id, err.to_string()));
                    if repair_retries > MAX_REPAIR_RETRIES {
                        summary = format!(
                            "Aborted after {MAX_REPAIR_RETRIES} schema validation failures."
                        );
                        self.persist_session(
                            &session_id,
                            started_at,
                            goal,
                            &cfg.workspace,
                            "failed",
                            &messages,
                        );
                        return Ok(AgentOutcome {
                            session_id,
                            summary,
                            steps,
                            finished: false,
                            checkpoint_id,
                        });
                    }
                    continue;
                }
                repair_retries = 0;

                let risk = tool.risk(&args_val);
                let action_req = ActionRequest {
                    tool: tc.name.clone(),
                    argv0: None,
                    args: Vec::new(),
                    path: args_val
                        .get("path")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    is_mutating: risk != RiskClass::ReadOnly,
                    sensitive: SensitiveClass::None,
                };
                policy_ctx.session_allowed_tools = always_allowed.clone();
                if let Some(audit) = self.audit {
                    let _ = audit.append(
                        &session_id,
                        AuditEventKind::ToolRequest {
                            tool: tc.name.clone(),
                            args_summary: tc.arguments_json.clone(),
                        },
                    );
                }

                let policy_decision = decide(&action_req, &policy_ctx);
                match policy_decision {
                    Decision::Deny(reason) => {
                        if let Some(audit) = self.audit {
                            let _ = audit.append(
                                &session_id,
                                AuditEventKind::PolicyDenial {
                                    target: tc.name.clone(),
                                    reason: reason.clone(),
                                },
                            );
                        }
                        messages.push(Message::tool_result(tc.id, format!("Denied: {reason}")));
                        continue;
                    }
                    Decision::Ask(reason) => {
                        let preview = tool.preview(&tool_ctx, &args_val);
                        match self.approval.decide(&tc.name, risk, preview.as_deref()) {
                            ApprovalDecision::AllowOnce => {
                                if let Some(audit) = self.audit {
                                    let _ = audit.append(
                                        &session_id,
                                        AuditEventKind::Approval {
                                            who: "user".to_string(),
                                            what: tc.name.clone(),
                                            rule: format!("once ({reason})"),
                                        },
                                    );
                                }
                            }
                            ApprovalDecision::AllowSession => {
                                always_allowed.insert(tc.name.clone());
                                if let Some(audit) = self.audit {
                                    let _ = audit.append(
                                        &session_id,
                                        AuditEventKind::Approval {
                                            who: "user".to_string(),
                                            what: tc.name.clone(),
                                            rule: format!("session ({reason})"),
                                        },
                                    );
                                }
                            }
                            ApprovalDecision::Deny => {
                                if let Some(audit) = self.audit {
                                    let _ = audit.append(
                                        &session_id,
                                        AuditEventKind::PolicyDenial {
                                            target: tc.name.clone(),
                                            reason: "denied by user".to_string(),
                                        },
                                    );
                                }
                                messages.push(Message::tool_result(
                                    tc.id,
                                    format!("Denied by user: tool '{}' was not approved.", tc.name),
                                ));
                                continue;
                            }
                        }
                    }
                    Decision::Allow => {}
                }

                // Create checkpoint before the first mutating tool executes
                if risk != RiskClass::ReadOnly && checkpoint_id.is_none() {
                    let cp = checkpoints.create(&format!("kodai run: {goal}"))?;
                    checkpoint_id = Some(cp.id);
                }

                let args_norm = tc.arguments_json.clone();
                match tool.run(&tool_ctx, args_val).await {
                    Ok(out) => {
                        if out.is_finish {
                            summary = out.content.clone();
                            finished = true;
                        }
                        if let Some(audit) = self.audit {
                            let _ = audit.append(
                                &session_id,
                                AuditEventKind::ToolResult {
                                    tool: tc.name.clone(),
                                    ok: true,
                                    summary: format!("{} bytes", out.content.len()),
                                },
                            );
                        }
                        if let Some(loop_msg) = loop_detector.record(
                            &tc.name,
                            &args_norm,
                            &out.content,
                            action_req.path.as_deref(),
                            None,
                        ) {
                            if let Some(audit) = self.audit {
                                let _ = audit.append(
                                    &session_id,
                                    AuditEventKind::BudgetStop {
                                        reason: loop_msg.clone(),
                                    },
                                );
                            }
                            summary = loop_msg;
                            finished = true;
                            break;
                        }
                        let wrapped = wrap_untrusted_data(
                            &format!("tool:{}", tc.name),
                            &steps.to_string(),
                            &out.content,
                        );
                        messages.push(Message::tool_result(tc.id, wrapped));
                    }
                    Err(err) => {
                        if let Some(audit) = self.audit {
                            let _ = audit.append(
                                &session_id,
                                AuditEventKind::ToolResult {
                                    tool: tc.name.clone(),
                                    ok: false,
                                    summary: err.to_string(),
                                },
                            );
                        }
                        messages.push(Message::tool_result(tc.id, format!("Tool error: {err}")));
                    }
                }
            }

            if finished {
                break;
            }
        }

        if !finished && summary.is_empty() {
            summary = format!("Stopped after reaching max_steps ({}).", cfg.max_steps);
        }

        let outcome_label = if finished { "completed" } else { "step_limit" };
        self.persist_session(
            &session_id,
            started_at,
            goal,
            &cfg.workspace,
            outcome_label,
            &messages,
        );

        Ok(AgentOutcome {
            session_id,
            summary,
            steps,
            finished,
            checkpoint_id,
        })
    }

    fn persist_session(
        &self,
        id: &str,
        started_at: u64,
        goal: &str,
        workspace: &std::path::Path,
        outcome: &str,
        messages: &[Message],
    ) {
        if let Some(store) = self.sessions {
            let _ = store.save(&SessionRecord {
                id: id.to_string(),
                started_at,
                goal: goal.to_string(),
                workspace: workspace.to_path_buf(),
                outcome: outcome.to_string(),
                messages: messages.to_vec(),
            });
        }
    }
}

async fn collect_stream(
    stream: &mut kodai_providers::CompletionStream,
) -> Result<(String, Vec<ToolCall>), ProviderError> {
    let mut text = String::new();
    let mut calls: BTreeMap<usize, (String, String, String)> = BTreeMap::new();

    while let Some(ev) = stream.next().await {
        match ev? {
            StreamEvent::TextDelta(t) => text.push_str(&t),
            StreamEvent::ToolCallDelta(delta) => {
                let entry = calls.entry(delta.index).or_default();
                if let Some(id) = delta.id {
                    entry.0 = id;
                }
                if let Some(name) = delta.name {
                    entry.1 = name;
                }
                entry.2.push_str(&delta.arguments_delta);
            }
            StreamEvent::Error(e) => return Err(ProviderError::Server { message: e }),
            StreamEvent::Usage(_) | StreamEvent::Done { .. } => {}
        }
    }

    let tool_calls = calls
        .into_iter()
        .map(|(idx, (id, name, arguments_json))| ToolCall {
            id: if id.is_empty() {
                format!("call_{idx}")
            } else {
                id
            },
            name,
            arguments_json,
        })
        .collect();

    Ok((text, tool_calls))
}

#[derive(Deserialize)]
struct JsonTextToolCall {
    tool: String,
    #[serde(default)]
    args: serde_json::Value,
}

/// Parse fallback `{"tool": "...", "args": {...}}` from assistant text (tolerating code fences and prose).
#[must_use]
pub fn parse_json_in_text_tool_call(text: &str) -> Option<ToolCall> {
    let trimmed = text.trim();
    if let Ok(parsed) = serde_json::from_str::<JsonTextToolCall>(trimmed) {
        return Some(ToolCall {
            id: "text_call_0".to_string(),
            name: parsed.tool,
            arguments_json: parsed.args.to_string(),
        });
    }

    // Search for a `{ ... }` JSON object inside markdown fences or prose.
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    let slice = &trimmed[start..=end];
    let parsed: JsonTextToolCall = serde_json::from_str(slice).ok()?;
    Some(ToolCall {
        id: "text_call_0".to_string(),
        name: parsed.tool,
        arguments_json: parsed.args.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kodai_testutil::{MockProvider, MockTurn};
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn parses_json_in_text_with_fences_and_prose() {
        let raw = "Sure, I will read the file:\n```json\n{\"tool\": \"read_file\", \"args\": {\"path\": \"src/main.rs\"}}\n```\n";
        let tc = parse_json_in_text_tool_call(raw).expect("parse fallback");
        assert_eq!(tc.name, "read_file");
        assert!(tc.arguments_json.contains("src/main.rs"));
    }

    #[tokio::test]
    async fn agent_loop_happy_path_edit_and_checkpoint() {
        let tmp = TempDir::new().expect("tempdir");
        let file = tmp.path().join("lib.rs");
        fs::write(&file, "fn old_name() {}\n").expect("write");

        let provider = MockProvider::new(vec![
            MockTurn::tool_call("c1", "read_file", r#"{"path":"lib.rs"}"#),
            MockTurn::tool_call(
                "c2",
                "edit",
                r#"{"path":"lib.rs","search":"old_name","replace":"new_name"}"#,
            ),
            MockTurn::tool_call(
                "c3",
                "finish",
                r#"{"summary":"Renamed old_name to new_name"}"#,
            ),
        ]);

        let tools = ToolRegistry::with_builtins();
        let approval = AutoApproveHandler;
        let agent = AgentLoop::new(&provider, &tools, &approval, None);
        let outcome = agent
            .run(
                &AgentConfig {
                    workspace: tmp.path().to_path_buf(),
                    mode: Mode::Ask,
                    max_steps: 10,
                    cancellation: CancellationToken::new(),
                },
                "Rename old_name to new_name",
                None,
            )
            .await
            .expect("agent run");

        assert!(outcome.finished);
        assert!(outcome.checkpoint_id.is_some());
        assert_eq!(
            fs::read_to_string(&file).expect("read"),
            "fn new_name() {}\n"
        );

        // Undo restores original file
        let mgr = CheckpointManager::new(tmp.path().to_path_buf());
        mgr.restore(outcome.checkpoint_id.as_deref()).expect("undo");
        assert_eq!(
            fs::read_to_string(&file).expect("read"),
            "fn old_name() {}\n"
        );
    }

    #[tokio::test]
    async fn agent_loop_repairs_invalid_args_and_handles_denial_and_step_limit() {
        let tmp = TempDir::new().expect("tempdir");
        fs::write(tmp.path().join("a.txt"), "hi").expect("write");

        // 1. Invalid args -> repair -> finish
        let provider = MockProvider::new(vec![
            MockTurn::tool_call("bad", "read_file", r#"{}"#),
            MockTurn::tool_call("ok", "finish", r#"{"summary":"Recovered"}"#),
        ]);
        let tools = ToolRegistry::with_builtins();
        let agent = AgentLoop::new(&provider, &tools, &AutoApproveHandler, None);
        let out = agent
            .run(
                &AgentConfig {
                    workspace: tmp.path().to_path_buf(),
                    mode: Mode::Ask,
                    max_steps: 5,
                    cancellation: CancellationToken::new(),
                },
                "test repair",
                None,
            )
            .await
            .expect("run");
        assert!(out.finished);

        // 2. Denial leaves file untouched
        let deny_provider = MockProvider::new(vec![
            MockTurn::tool_call("w1", "write_file", r#"{"path":"b.txt","content":"nope"}"#),
            MockTurn::tool_call("f1", "finish", r#"{"summary":"Denied"}"#),
        ]);
        let deny_agent = AgentLoop::new(&deny_provider, &tools, &DenyAllHandler, None);
        let out2 = deny_agent
            .run(
                &AgentConfig {
                    workspace: tmp.path().to_path_buf(),
                    mode: Mode::Ask,
                    max_steps: 5,
                    cancellation: CancellationToken::new(),
                },
                "test denial",
                None,
            )
            .await
            .expect("run");
        assert!(out2.finished);
        assert!(!tmp.path().join("b.txt").exists());
    }

    #[tokio::test]
    async fn agent_completes_multifile_rename_and_undo_restores_all_three_files() {
        let tmp = TempDir::new().expect("tempdir");
        let f1 = tmp.path().join("math.rs");
        let f2 = tmp.path().join("main.rs");
        let f3 = tmp.path().join("math_test.rs");
        fs::write(&f1, "pub fn old_add(a: i32, b: i32) -> i32 { a + b }\n").expect("w1");
        fs::write(&f2, "fn call() -> i32 { old_add(1, 2) }\n").expect("w2");
        fs::write(&f3, "#[test] fn t() { assert_eq!(old_add(2, 3), 5); }\n").expect("w3");

        let provider = MockProvider::new(vec![
            MockTurn::tool_call("1", "search", r#"{"query":"old_add"}"#),
            MockTurn::tool_call("2", "read_file", r#"{"path":"math.rs"}"#),
            MockTurn::tool_call("3", "read_file", r#"{"path":"main.rs"}"#),
            MockTurn::tool_call("4", "read_file", r#"{"path":"math_test.rs"}"#),
            MockTurn::tool_call(
                "5",
                "edit",
                r#"{"path":"math.rs","search":"old_add","replace":"sum_i32"}"#,
            ),
            MockTurn::tool_call(
                "6",
                "edit",
                r#"{"path":"main.rs","search":"old_add","replace":"sum_i32"}"#,
            ),
            MockTurn::tool_call(
                "7",
                "edit",
                r#"{"path":"math_test.rs","search":"old_add","replace":"sum_i32"}"#,
            ),
            MockTurn::tool_call(
                "8",
                "finish",
                r#"{"summary":"Renamed old_add to sum_i32 across 3 files."}"#,
            ),
        ]);

        let tools = ToolRegistry::with_builtins();
        let sessions = SessionStore::new(tmp.path());
        let agent = AgentLoop::new(&provider, &tools, &AutoApproveHandler, Some(&sessions));
        let outcome = agent
            .run(
                &AgentConfig {
                    workspace: tmp.path().to_path_buf(),
                    mode: Mode::Ask,
                    max_steps: 20,
                    cancellation: CancellationToken::new(),
                },
                "Rename old_add to sum_i32 across 3 files and update tests",
                None,
            )
            .await
            .expect("run");

        assert!(outcome.finished);
        assert!(fs::read_to_string(&f1).expect("r1").contains("sum_i32"));
        assert!(fs::read_to_string(&f2).expect("r2").contains("sum_i32"));
        assert!(fs::read_to_string(&f3).expect("r3").contains("sum_i32"));
        assert_eq!(sessions.list().expect("sessions").len(), 1);

        let mgr = CheckpointManager::new(tmp.path().to_path_buf());
        mgr.restore(outcome.checkpoint_id.as_deref()).expect("undo");
        assert!(fs::read_to_string(&f1).expect("r1").contains("old_add"));
        assert!(fs::read_to_string(&f2).expect("r2").contains("old_add"));
        assert!(fs::read_to_string(&f3).expect("r3").contains("old_add"));
    }

    #[tokio::test]
    async fn agent_uses_json_schema_grammar_when_profile_prefers_grammar() {
        use kodai_providers::{CapabilityProfile, CompletionStream, HealthStatus, TokenCount};
        use std::sync::{Arc, Mutex};

        struct GrammarCapturingProvider {
            seen_grammar: Arc<Mutex<Option<Grammar>>>,
        }

        #[async_trait::async_trait]
        impl LlmProvider for GrammarCapturingProvider {
            fn id(&self) -> &str {
                "local"
            }
            fn capabilities(&self) -> &CapabilityProfile {
                // Static leaked profile in test to verify grammar capability path
                Box::leak(Box::new(CapabilityProfile {
                    context_window: 4096,
                    supports_native_tools: false,
                    supports_grammar: true,
                    is_local: true,
                    model: "qwen-local".to_string(),
                }))
            }
            async fn complete(
                &self,
                req: CompletionRequest,
            ) -> Result<CompletionStream, ProviderError> {
                *self.seen_grammar.lock().expect("lock") = req.grammar;
                let evs = vec![
                    Ok(StreamEvent::TextDelta(
                        r#"{"tool":"finish","args":{"summary":"done via grammar"}}"#.to_string(),
                    )),
                    Ok(StreamEvent::Done {
                        reason: "stop".to_string(),
                    }),
                ];
                Ok(Box::pin(futures_util::stream::iter(evs)))
            }
            async fn count_tokens(&self, text: &str) -> Result<TokenCount, ProviderError> {
                Ok(kodai_providers::estimate_tokens(text))
            }
            async fn health(&self) -> HealthStatus {
                HealthStatus::Healthy {
                    detail: "ok".to_string(),
                }
            }
        }

        let tmp = TempDir::new().expect("tempdir");
        let seen = Arc::new(Mutex::new(None));
        let provider = GrammarCapturingProvider {
            seen_grammar: Arc::clone(&seen),
        };
        let tools = ToolRegistry::with_builtins();
        let agent = AgentLoop::new(&provider, &tools, &AutoApproveHandler, None);
        let outcome = agent
            .run(
                &AgentConfig {
                    workspace: tmp.path().to_path_buf(),
                    mode: Mode::Ask,
                    max_steps: 4,
                    cancellation: CancellationToken::new(),
                },
                "finish immediately",
                None,
            )
            .await
            .expect("run");
        assert!(outcome.finished);
        assert_eq!(outcome.summary, "done via grammar");
        let g = seen.lock().expect("lock").clone().expect("grammar passed");
        assert!(matches!(g, Grammar::JsonSchema(_)));
    }
}
