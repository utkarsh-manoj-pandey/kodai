//! Permission engine, rule DSL, autonomy modes, project approval persistence,
//! and untrusted-content taint tracking.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use globset::GlobBuilder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Autonomy mode governing default rule bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutonomyMode {
    /// Read-only planning: all mutating/exec actions denied.
    Plan,
    /// Ask before mutating/exec actions (default).
    #[default]
    Ask,
    /// Allow safe/allow-listed actions; ask for risky classes.
    Auto,
}

/// Rule decision in TOML.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleDecision {
    /// Allow without prompting.
    Allow,
    /// Prompt the user for confirmation.
    Ask,
    /// Deny unconditionally.
    Deny,
}

/// Approval persistence scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleScope {
    /// Single invocation only.
    Once,
    /// Current session only.
    Session,
    /// Persisted in `.kodai/approvals.toml` with exact rule text + hash.
    Project,
    /// Global user config.
    Global,
}

/// Sensitive action categories affected by [`TaintState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveClass {
    /// Normal read-only workspace access.
    None,
    /// Outbound network request.
    Network,
    /// Shell command with side effects.
    ShellSideEffect,
    /// File write outside the declared plan.
    WriteOutsidePlan,
    /// Reading potential secret/credential files.
    SecretRead,
}

/// Runtime taint tracking for untrusted external content.
#[derive(Debug, Clone, Default)]
pub struct TaintState {
    tainted: bool,
    sources: Vec<String>,
}

impl TaintState {
    /// Create a clean (untainted) state.
    #[must_use]
    pub fn clean() -> Self {
        Self::default()
    }

    /// Mark context as tainted by an untrusted source (e.g. `web:...`, `mcp:...`).
    pub fn mark_tainted(&mut self, source: impl Into<String>) {
        self.tainted = true;
        if self.sources.len() < 32 {
            self.sources.push(source.into());
        }
    }

    /// Whether context is currently tainted.
    #[must_use]
    pub fn is_tainted(&self) -> bool {
        self.tainted
    }

    /// Recorded untrusted sources.
    #[must_use]
    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    /// Clear taint after explicit user confirmation for the tainted step.
    pub fn clear_on_user_confirmation(&mut self) {
        self.tainted = false;
        self.sources.clear();
    }
}

/// A single permission rule parsed from TOML (`[[permissions.rules]]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionRule {
    /// Tool name (e.g. `"shell"`, `"write_file"`, `"edit"`).
    pub tool: String,
    /// Exact `argv[0]` match (for shell/exec).
    #[serde(default)]
    pub argv0: Option<String>,
    /// Match any `argv[0]` in this list.
    #[serde(default)]
    pub any_of_argv0: Vec<String>,
    /// Required `argv[1..]` prefix.
    #[serde(default)]
    pub args_prefix: Vec<String>,
    /// Glob pattern for target path.
    #[serde(default)]
    pub path_glob: Option<String>,
    /// Decision (`allow` | `ask` | `deny`).
    pub decision: RuleDecision,
    /// Optional human-readable reason.
    #[serde(default)]
    pub reason: Option<String>,
}

impl PermissionRule {
    /// Specificity score (higher = more specific).
    #[must_use]
    pub fn specificity(&self) -> u32 {
        let mut score = 1; // tool match
        if self.argv0.is_some() {
            score += 10;
        }
        if !self.any_of_argv0.is_empty() {
            score += 5;
        }
        score += (self.args_prefix.len() as u32) * 4;
        if self.path_glob.is_some() {
            score += 8;
        }
        score
    }

    fn matches(&self, req: &ActionRequest) -> bool {
        if self.tool != "*" && self.tool != req.tool {
            return false;
        }
        if let Some(ref expected_argv0) = self.argv0 {
            if req.argv0.as_deref() != Some(expected_argv0.as_str()) {
                return false;
            }
        }
        if !self.any_of_argv0.is_empty() {
            let Some(ref actual) = req.argv0 else {
                return false;
            };
            if !self.any_of_argv0.iter().any(|a| a == actual) {
                return false;
            }
        }
        if !self.args_prefix.is_empty() {
            if req.args.len() < self.args_prefix.len() {
                return false;
            }
            if req.args[..self.args_prefix.len()] != self.args_prefix[..] {
                return false;
            }
        }
        if let Some(ref glob_pat) = self.path_glob {
            let Some(ref path) = req.path else {
                return false;
            };
            let Ok(glob) = GlobBuilder::new(glob_pat).case_insensitive(true).build() else {
                return false;
            };
            let matcher = glob.compile_matcher();
            let norm = path.replace('\\', "/");
            if !matcher.is_match(&norm) {
                return false;
            }
        }
        true
    }
}

/// Errors loading or validating permission rules.
#[derive(Debug, Error)]
pub enum PermissionError {
    /// Invalid TOML or rule syntax.
    #[error(
        "Invalid permission rule configuration.\n\
         Why: {reason}\n\
         Try: fix the rule syntax in your `kodai.toml` or `.kodai/approvals.toml`."
    )]
    InvalidRules {
        /// Detail.
        reason: String,
    },

    /// Contradictory rules at identical specificity.
    #[error(
        "Contradictory permission rules detected.\n\
         Why: {reason}\n\
         Try: remove or narrow one of the conflicting rules."
    )]
    Contradiction {
        /// Detail.
        reason: String,
    },

    /// Persisted project approval file failed integrity/no-widening check.
    #[error(
        "Project approval store verification failed.\n\
         Why: {reason}\n\
         Try: delete `.kodai/approvals.toml` and re-approve interactively."
    )]
    TamperedStore {
        /// Detail.
        reason: String,
    },
}

/// Validated rule set plus any shadowed-rule warnings.
#[derive(Debug, Clone, Default)]
pub struct RuleSet {
    /// Validated rules.
    pub rules: Vec<PermissionRule>,
    /// Warnings about rules shadowed by earlier/identical-specificity rules.
    pub warnings: Vec<String>,
}

impl RuleSet {
    /// Validate a list of [`PermissionRule`]s, rejecting contradictions and
    /// flagging shadowed rules.
    pub fn from_rules(rules: Vec<PermissionRule>) -> Result<Self, PermissionError> {
        let mut warnings = Vec::new();
        for (i, r) in rules.iter().enumerate() {
            if r.tool.trim().is_empty() {
                return Err(PermissionError::InvalidRules {
                    reason: format!("rule #{i} has empty `tool`"),
                });
            }
            if r.argv0.is_some() && !r.any_of_argv0.is_empty() {
                return Err(PermissionError::InvalidRules {
                    reason: format!("rule #{i} cannot set both `argv0` and `any_of_argv0`"),
                });
            }
            if let Some(ref pat) = r.path_glob {
                GlobBuilder::new(pat)
                    .build()
                    .map_err(|e| PermissionError::InvalidRules {
                        reason: format!("rule #{i} has invalid `path_glob` '{pat}': {e}"),
                    })?;
            }
            for (j, other) in rules.iter().enumerate().skip(i + 1) {
                if same_selector(r, other) {
                    if r.decision != other.decision {
                        return Err(PermissionError::Contradiction {
                            reason: format!(
                                "rules #{i} and #{j} for tool '{}' have identical selectors \
                                 but conflicting decisions ({:?} vs {:?})",
                                r.tool, r.decision, other.decision
                            ),
                        });
                    }
                    warnings.push(format!(
                        "rule #{j} for tool '{}' is shadowed by identical rule #{i}",
                        other.tool
                    ));
                }
            }
        }
        Ok(Self { rules, warnings })
    }
}

fn same_selector(a: &PermissionRule, b: &PermissionRule) -> bool {
    a.tool == b.tool
        && a.argv0 == b.argv0
        && a.any_of_argv0 == b.any_of_argv0
        && a.args_prefix == b.args_prefix
        && a.path_glob == b.path_glob
}

/// Request evaluated by [`decide`].
#[derive(Debug, Clone)]
pub struct ActionRequest {
    /// Tool name (`"read_file"`, `"edit"`, `"write_file"`, `"shell"`, etc.).
    pub tool: String,
    /// For command execution: `argv[0]`.
    pub argv0: Option<String>,
    /// For command execution: `argv[1..]`.
    pub args: Vec<String>,
    /// Target workspace-relative path, if any.
    pub path: Option<String>,
    /// Whether the action mutates state or runs external commands.
    pub is_mutating: bool,
    /// Sensitive class for taint enforcement.
    pub sensitive: SensitiveClass,
}

/// Evaluation context for [`decide`].
#[derive(Debug, Clone, Default)]
pub struct PolicyCtx {
    /// Active autonomy mode.
    pub mode: AutonomyMode,
    /// Configured rules (global + project + persisted exact approvals).
    pub rules: RuleSet,
    /// Tools approved for the current session.
    pub session_allowed_tools: HashSet<String>,
    /// Current taint state.
    pub taint: TaintState,
}

/// Result of [`decide`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Execute without prompting.
    Allow,
    /// Prompt user with explanation.
    Ask(String),
    /// Block unconditionally with explanation.
    Deny(String),
}

/// Evaluate `req` against `ctx` using deny-wins and most-specific-match semantics.
#[must_use]
pub fn decide(req: &ActionRequest, ctx: &PolicyCtx) -> Decision {
    let mut best_allow: Option<(u32, &PermissionRule)> = None;
    let mut best_ask: Option<(u32, &PermissionRule)> = None;
    let mut best_deny: Option<(u32, &PermissionRule)> = None;

    for rule in &ctx.rules.rules {
        if !rule.matches(req) {
            continue;
        }
        let spec = rule.specificity();
        match rule.decision {
            RuleDecision::Deny => {
                if best_deny.is_none_or(|(s, _)| spec > s) {
                    best_deny = Some((spec, rule));
                }
            }
            RuleDecision::Ask => {
                if best_ask.is_none_or(|(s, _)| spec > s) {
                    best_ask = Some((spec, rule));
                }
            }
            RuleDecision::Allow => {
                if best_allow.is_none_or(|(s, _)| spec > s) {
                    best_allow = Some((spec, rule));
                }
            }
        }
    }

    // Deny always wins over Ask and Allow.
    if let Some((_, rule)) = best_deny {
        return Decision::Deny(
            rule.reason
                .clone()
                .unwrap_or_else(|| format!("denied by policy rule for tool '{}'", rule.tool)),
        );
    }

    // Plan mode denies all mutating actions.
    if ctx.mode == AutonomyMode::Plan && req.is_mutating {
        return Decision::Deny(format!(
            "plan mode is read-only; mutating tool '{}' is denied",
            req.tool
        ));
    }

    // Taint tracking forces sensitive classes to Ask regardless of Allow rules.
    if ctx.taint.is_tainted() && req.sensitive != SensitiveClass::None {
        return Decision::Ask(format!(
            "context is tainted by untrusted content ({}); explicit confirmation required for {:?}",
            ctx.taint.sources().join(", "),
            req.sensitive
        ));
    }

    // Explicit Ask rule beats Allow at equal or higher specificity; if an Ask rule
    // exists and Allow is not strictly more specific, prefer Ask (fail-closed).
    if let Some((ask_spec, rule)) = best_ask {
        let allow_more_specific = best_allow.is_some_and(|(allow_spec, _)| allow_spec > ask_spec);
        if !allow_more_specific {
            return Decision::Ask(
                rule.reason
                    .clone()
                    .unwrap_or_else(|| format!("confirmation required for tool '{}'", rule.tool)),
            );
        }
    }

    if best_allow.is_some() {
        return Decision::Allow;
    }

    if !req.is_mutating && req.sensitive == SensitiveClass::None {
        return Decision::Allow;
    }

    // Sensitive actions still require confirmation even if the tool name was session-allowed.
    if ctx.session_allowed_tools.contains(&req.tool)
        && ctx.mode != AutonomyMode::Plan
        && req.sensitive == SensitiveClass::None
    {
        return Decision::Allow;
    }

    match ctx.mode {
        AutonomyMode::Plan => Decision::Allow, // non-mutating already handled above
        AutonomyMode::Ask => {
            Decision::Ask(format!("tool '{}' requires approval in Ask mode", req.tool))
        }
        AutonomyMode::Auto => {
            if req.sensitive == SensitiveClass::None {
                Decision::Allow
            } else {
                Decision::Ask(format!(
                    "sensitive action ({:?}) for tool '{}' requires confirmation",
                    req.sensitive, req.tool
                ))
            }
        }
    }
}

/// Persisted project-scoped approval entry storing the exact rule text and SHA-256.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedApproval {
    /// Exact TOML-serialized rule text.
    pub exact_rule_toml: String,
    /// Hex-encoded SHA-256 of `exact_rule_toml`.
    pub rule_sha256: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalsFile {
    version: u32,
    approvals: Vec<PersistedApproval>,
}

/// Load and verify persisted project approvals (refuses widening or tampered hashes).
pub fn load_project_approvals(path: &Path) -> Result<Vec<PermissionRule>, PermissionError> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path).map_err(|e| PermissionError::TamperedStore {
        reason: format!("cannot read '{}': {e}", path.display()),
    })?;
    let file: ApprovalsFile = toml::from_str(&raw).map_err(|e| PermissionError::TamperedStore {
        reason: format!("invalid approvals TOML: {e}"),
    })?;
    if file.version != 1 {
        return Err(PermissionError::TamperedStore {
            reason: format!("unsupported approvals version {}", file.version),
        });
    }
    let mut out = Vec::new();
    for entry in file.approvals {
        let computed = sha256_hex(entry.exact_rule_toml.as_bytes());
        if computed != entry.rule_sha256 {
            return Err(PermissionError::TamperedStore {
                reason: "approval hash mismatch (possible tampering)".to_string(),
            });
        }
        let rule: PermissionRule =
            toml::from_str(&entry.exact_rule_toml).map_err(|e| PermissionError::TamperedStore {
                reason: format!("corrupt persisted rule: {e}"),
            })?;
        // Never allow wildcard widening in persisted project approvals.
        if rule.tool == "*" || rule.decision != RuleDecision::Allow {
            return Err(PermissionError::TamperedStore {
                reason: "persisted project approval attempted wildcard or non-allow rule"
                    .to_string(),
            });
        }
        out.push(rule);
    }
    Ok(out)
}

/// Save a single exact `Allow` rule to `.kodai/approvals.toml` with its SHA-256 hash.
pub fn save_project_approval(path: &Path, rule: &PermissionRule) -> Result<(), PermissionError> {
    if rule.tool == "*" || rule.decision != RuleDecision::Allow {
        return Err(PermissionError::InvalidRules {
            reason: "only exact, non-wildcard Allow rules may be persisted".to_string(),
        });
    }
    let mut existing = if path.exists() {
        let verified = load_project_approvals(path)?;
        let mut approvals = Vec::with_capacity(verified.len());
        for existing_rule in verified {
            let exact_toml =
                toml::to_string(&existing_rule).map_err(|e| PermissionError::InvalidRules {
                    reason: format!("failed to re-serialize verified rule: {e}"),
                })?;
            let hash = sha256_hex(exact_toml.as_bytes());
            approvals.push(PersistedApproval {
                exact_rule_toml: exact_toml,
                rule_sha256: hash,
            });
        }
        ApprovalsFile {
            version: 1,
            approvals,
        }
    } else {
        ApprovalsFile {
            version: 1,
            approvals: Vec::new(),
        }
    };

    let exact_toml = toml::to_string(rule).map_err(|e| PermissionError::InvalidRules {
        reason: format!("failed to serialize rule: {e}"),
    })?;
    let hash = sha256_hex(exact_toml.as_bytes());
    if !existing.approvals.iter().any(|a| a.rule_sha256 == hash) {
        existing.approvals.push(PersistedApproval {
            exact_rule_toml: exact_toml,
            rule_sha256: hash,
        });
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to create '{}': {e}", parent.display()),
        })?;
    }
    let serialized =
        toml::to_string_pretty(&existing).map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to serialize approvals file: {e}"),
        })?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp =
        tempfile::NamedTempFile::new_in(parent).map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to create temp file in '{}': {e}", parent.display()),
        })?;
    use std::io::Write;
    tmp.write_all(serialized.as_bytes())
        .map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to write temp approvals file: {e}"),
        })?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to fsync temp approvals file: {e}"),
        })?;
    tmp.persist(path)
        .map_err(|e| PermissionError::InvalidRules {
            reason: format!("failed to commit '{}': {}", path.display(), e.error),
        })?;
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn shell_req(argv0: &str, args: &[&str], sensitive: SensitiveClass) -> ActionRequest {
        ActionRequest {
            tool: "shell".to_string(),
            argv0: Some(argv0.to_string()),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            path: None,
            is_mutating: true,
            sensitive,
        }
    }

    #[test]
    fn deny_always_wins_over_more_specific_allow() {
        let rules = RuleSet::from_rules(vec![
            PermissionRule {
                tool: "shell".to_string(),
                argv0: Some("sudo".to_string()),
                any_of_argv0: vec![],
                args_prefix: vec!["ls".to_string()],
                path_glob: None,
                decision: RuleDecision::Allow,
                reason: None,
            },
            PermissionRule {
                tool: "shell".to_string(),
                argv0: None,
                any_of_argv0: vec!["sudo".to_string(), "su".to_string()],
                args_prefix: vec![],
                path_glob: None,
                decision: RuleDecision::Deny,
                reason: Some("privilege escalation blocked".to_string()),
            },
        ])
        .expect("valid rules");

        let ctx = PolicyCtx {
            mode: AutonomyMode::Auto,
            rules,
            ..Default::default()
        };
        let dec = decide(
            &shell_req("sudo", &["ls"], SensitiveClass::ShellSideEffect),
            &ctx,
        );
        assert!(matches!(dec, Decision::Deny(_)));
    }

    #[test]
    fn taint_forces_ask_even_when_allow_rule_matches() {
        let rules = RuleSet::from_rules(vec![PermissionRule {
            tool: "shell".to_string(),
            argv0: Some("curl".to_string()),
            any_of_argv0: vec![],
            args_prefix: vec![],
            path_glob: None,
            decision: RuleDecision::Allow,
            reason: None,
        }])
        .expect("rules");

        let mut taint = TaintState::clean();
        taint.mark_tainted("web:https://example.com");

        let ctx = PolicyCtx {
            mode: AutonomyMode::Auto,
            rules,
            taint,
            ..Default::default()
        };
        let dec = decide(
            &shell_req("curl", &["https://evil.test"], SensitiveClass::Network),
            &ctx,
        );
        assert!(matches!(dec, Decision::Ask(_)));

        // After explicit user confirmation, taint clears and Allow applies again.
        let mut ctx2 = ctx;
        ctx2.taint.clear_on_user_confirmation();
        let dec2 = decide(
            &shell_req("curl", &["https://evil.test"], SensitiveClass::Network),
            &ctx2,
        );
        assert_eq!(dec2, Decision::Allow);
    }

    #[test]
    fn rejects_contradictory_rules_and_detects_tampered_persisted_approvals() {
        let err = RuleSet::from_rules(vec![
            PermissionRule {
                tool: "edit".to_string(),
                argv0: None,
                any_of_argv0: vec![],
                args_prefix: vec![],
                path_glob: Some("src/**".to_string()),
                decision: RuleDecision::Allow,
                reason: None,
            },
            PermissionRule {
                tool: "edit".to_string(),
                argv0: None,
                any_of_argv0: vec![],
                args_prefix: vec![],
                path_glob: Some("src/**".to_string()),
                decision: RuleDecision::Deny,
                reason: None,
            },
        ]);
        assert!(matches!(err, Err(PermissionError::Contradiction { .. })));

        let dir = TempDir::new().expect("tempdir");
        let store = dir.path().join("approvals.toml");
        let rule = PermissionRule {
            tool: "shell".to_string(),
            argv0: Some("cargo".to_string()),
            any_of_argv0: vec![],
            args_prefix: vec!["test".to_string()],
            path_glob: None,
            decision: RuleDecision::Allow,
            reason: None,
        };
        save_project_approval(&store, &rule).expect("save");
        let loaded = load_project_approvals(&store).expect("load");
        assert_eq!(loaded, vec![rule]);

        // Tamper with the persisted file -> must fail verification.
        let raw = fs::read_to_string(&store).expect("read");
        let tampered = raw.replace("cargo", "sudo");
        fs::write(&store, tampered).expect("write");
        assert!(matches!(
            load_project_approvals(&store),
            Err(PermissionError::TamperedStore { .. })
        ));
    }
}
